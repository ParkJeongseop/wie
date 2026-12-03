use alloc::{
    boxed::Box,
    collections::BTreeMap,
    format,
    string::{String, ToString},
    vec,
    vec::Vec,
};
use core::pin::Pin;

use wie_backend::{Emulator, Event, GuestMemory, Options, Platform, System, TaskRunner};
use wie_core_arm::{Allocator, ArmCore};
use wie_util::{Result, WieError, read_generic, write_generic};

use crate::{
    resource::ResourceFile,
    runtime::{Brew, Interface, alloc, create_display, run},
};

/// Where a module is loaded. The two words before it hold the helper table's version and address.
const MODULE_BASE: u32 = 0x0010_0000;
const HELPER_VERSION: u32 = 0x0001_0000;

struct BrewTaskRunner {
    core: ArmCore,
}

#[async_trait::async_trait]
impl TaskRunner for BrewTaskRunner {
    async fn run(&self, future: Pin<Box<dyn Future<Output = Result<()>> + Send>>) -> Result<()> {
        self.core.run_in_thread(move || future)?.await
    }
}

/// A BREW application: a native ARM module (`.mod`) with a module information file (`.mif`)
/// that names its applet class.
pub struct BrewEmulator {
    core: ArmCore,
    system: System,
}

fn extension(name: &str, wanted: &str) -> bool {
    name.to_ascii_lowercase().ends_with(wanted)
}

impl BrewEmulator {
    pub fn loadable_archive(files: &BTreeMap<String, Vec<u8>>) -> bool {
        files.keys().any(|x| extension(x, ".mod")) && files.keys().any(|x| extension(x, ".mif"))
    }

    fn information(files: &BTreeMap<String, Vec<u8>>) -> Option<(&String, ResourceFile)> {
        let (name, data) = files.iter().find(|x| extension(x.0, ".mif"))?;
        Some((name, ResourceFile::parse(data.clone())?))
    }

    pub fn archive_title(files: &BTreeMap<String, Vec<u8>>) -> Option<String> {
        Self::information(files)?.1.applet_name()
    }

    /// The item number the carrier gave the application, which names its information file.
    pub fn archive_id(files: &BTreeMap<String, Vec<u8>>) -> Option<String> {
        let (name, _) = Self::information(files)?;
        let stem = name.rsplit('/').next()?;
        Some(stem[..stem.len() - 4].to_string())
    }

    pub fn from_archive(platform: Box<dyn Platform>, files: BTreeMap<String, Vec<u8>>, options: Options) -> Result<Self> {
        let (module_name, module) = files
            .iter()
            .find(|x| extension(x.0, ".mod"))
            .ok_or_else(|| WieError::FatalError("No module in the archive".into()))?;
        let (_, information) = Self::information(&files).ok_or_else(|| WieError::FatalError("No module information file".into()))?;
        let class_id = information
            .applet_class()
            .ok_or_else(|| WieError::FatalError("The module information file declares no applet".into()))?;
        let id = Self::archive_id(&files).unwrap_or_default();
        // Paths a module uses are relative to the directory its code is in.
        let directory = module_name.rsplit_once('/').map(|x| format!("{}/", x.0)).unwrap_or_default();
        tracing::info!("Loading BREW module {module_name}, applet {class_id:#x}");

        let mut core = ArmCore::new(options)?;
        let system = System::new(platform, &id, &id, BrewTaskRunner { core: core.clone() });

        let mut names = BTreeMap::new();
        for (name, data) in &files {
            let Some(relative) = name.strip_prefix(&directory) else {
                continue;
            };
            system.filesystem().add_virtual(relative, data.clone());
            names.insert(relative.to_ascii_lowercase(), relative.to_string());
        }

        Allocator::init(&mut core)?;
        let brew = Brew::new(&system, class_id, names);
        let module = module.clone();
        let mut core_clone = core.clone();
        system.spawn(async move || Self::start(&mut core_clone, &brew, module, class_id).await);

        Ok(Self { core, system })
    }

    #[tracing::instrument(name = "start", skip_all)]
    async fn start(core: &mut ArmCore, brew: &Brew, module: Vec<u8>, class_id: u32) -> Result<()> {
        let result = Self::load(core, brew, module, class_id).await;
        result.map_err(|error| match error {
            WieError::FatalError(message) => WieError::FatalError(format!("{message}{}", core.dump_reg_stack(MODULE_BASE))),
            WieError::InvalidMemoryAccess(address) => {
                WieError::FatalError(format!("Invalid memory access at {address:#x}{}", core.dump_reg_stack(MODULE_BASE)))
            }
            error => error,
        })
    }

    async fn load(core: &mut ArmCore, brew: &Brew, module: Vec<u8>, class_id: u32) -> Result<()> {
        brew.register(core)?;
        brew.load_removed().await;
        let helpers = brew.helper_table(core)?;

        let mut image = vec![0u8; 0x1000];
        image[0xff8..0xffc].copy_from_slice(&HELPER_VERSION.to_le_bytes());
        image[0xffc..].copy_from_slice(&helpers.to_le_bytes());
        image.extend_from_slice(&module);
        core.load(&image, MODULE_BASE - 0x1000, image.len())?;
        // A handset has its boot ROM at the bottom of memory, so a module that reads through a
        // null pointer or an unrelocated address gets a value instead of a fault, and writes
        // there do nothing. Several modules only work because of that.
        core.map(0, MODULE_BASE - 0x1000)?;
        core.prepare_execution().await?;

        let shell = brew.new_object(core, Interface::Shell, 8)?;
        let display = create_display(core, brew)?;
        {
            let mut state = brew.state.lock();
            state.shell = shell;
            state.display = display;
        }

        let output = alloc(core, 4)?;
        let status: u32 = core.run_function(MODULE_BASE, &[shell, helpers, output]).await?;
        let module: u32 = read_generic(core, output)?;
        if status != 0 || module == 0 {
            return Err(WieError::FatalError(format!("The module did not load: error {status}")));
        }

        // The module object's third method creates the applet.
        write_generic(core, output, 0u32)?;
        brew.state.lock().applet_slot = output;
        let table: u32 = read_generic(core, module)?;
        let create: u32 = read_generic(core, table + 8)?;
        let status: u32 = core.run_function(create, &[module, shell, class_id, output]).await?;
        let applet: u32 = read_generic(core, output)?;
        if status != 0 || applet == 0 {
            return Err(WieError::FatalError(format!(
                "The module created no applet {class_id:#x}: error {status}"
            )));
        }
        tracing::info!("Applet {class_id:#x} at {applet:#x}");

        run(core, brew).await
    }
}

impl Emulator for BrewEmulator {
    fn is_preparing(&self) -> bool {
        self.core.is_preparing()
    }

    fn handle_event(&mut self, event: Event) {
        self.system.event_queue().push(event)
    }

    fn tick(&mut self) -> Result<()> {
        self.system.tick()
    }

    fn memory(&mut self) -> Option<&mut dyn GuestMemory> {
        Some(&mut self.core)
    }
}

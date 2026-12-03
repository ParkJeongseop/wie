use alloc::{
    boxed::Box,
    collections::BTreeMap,
    format,
    string::{String, ToString},
    sync::Arc,
    vec::Vec,
};
use core::pin::Pin;

use wie_backend::{Emulator, Event, GuestMemory, Options, Platform, System, TaskRunner};
use wie_core_arm::{Allocator, ArmCore};
use wie_util::{Result, WieError, read_generic, write_generic};

use crate::{
    resource::ResourceFile,
    runtime::{Brew, Interface, MODULE_BASE, alloc, create_display, run},
};

struct BrewTaskRunner {
    core: ArmCore,
}

#[async_trait::async_trait]
impl TaskRunner for BrewTaskRunner {
    async fn run(&self, future: Pin<Box<dyn Future<Output = Result<()>> + Send>>) -> Result<()> {
        self.core.run_in_thread(move || future)?.await
    }
}

struct Package<'a> {
    id: String,
    information: ResourceFile,
    module_name: &'a String,
    module: &'a Vec<u8>,
    extensions: Vec<(u32, Vec<u8>)>,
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

    /// The application's module information file, its module, and the extension modules packed
    /// with it by the classes they export. A file's module is in a directory named after the file.
    fn package(files: &BTreeMap<String, Vec<u8>>) -> Option<Package<'_>> {
        let split = |name: &str| {
            let (directory, file) = name.rsplit_once('/').map(|x| (format!("{}/", x.0), x.1)).unwrap_or((String::new(), name));
            let stem = &file[..file.len() - 4];
            // The file may itself be inside the directory named after it.
            if directory.ends_with(&format!("{stem}/")) {
                directory
            } else {
                format!("{directory}{stem}/")
            }
        };
        let described: Vec<(&String, ResourceFile)> = files
            .iter()
            .filter(|x| extension(x.0, ".mif"))
            .filter_map(|x| Some((x.0, ResourceFile::parse(x.1.clone())?)))
            .collect();
        let module_under = |directory: &str| files.iter().find(|x| extension(x.0, ".mod") && x.0.starts_with(directory));

        let position = described.iter().position(|x| x.1.applet_class().is_some())?;
        let mut extensions = Vec::new();
        let mut extension_directories = Vec::new();
        for (name, information) in described.iter().enumerate().filter(|x| x.0 != position).map(|x| x.1) {
            let directory = split(name);
            if let Some((_, module)) = module_under(&directory) {
                extensions.extend(information.exported_classes().into_iter().map(|class| (class, module.clone())));
                extension_directories.push(directory);
            }
        }

        let (name, _) = &described[position];
        let (module_name, module) = module_under(&split(name)).or_else(|| {
            files
                .iter()
                .find(|x| extension(x.0, ".mod") && !extension_directories.iter().any(|directory| x.0.starts_with(directory)))
        })?;
        let (name, information) = described.into_iter().nth(position)?;
        let stem = name.rsplit('/').next()?;
        Some(Package {
            id: stem[..stem.len() - 4].to_string(),
            information,
            module_name,
            module,
            extensions,
        })
    }

    pub fn archive_title(files: &BTreeMap<String, Vec<u8>>) -> Option<String> {
        Self::package(files)?.information.applet_name()
    }

    /// The application's picture, as the bitmap file its information file carries.
    pub fn archive_icon(files: &BTreeMap<String, Vec<u8>>) -> Option<Vec<u8>> {
        Some(Self::package(files)?.information.largest_image()?.to_vec())
    }

    /// The item number the carrier gave the application, which names its information file.
    pub fn archive_id(files: &BTreeMap<String, Vec<u8>>) -> Option<String> {
        Some(Self::package(files)?.id)
    }

    pub fn from_archive(platform: Box<dyn Platform>, files: BTreeMap<String, Vec<u8>>, options: Options) -> Result<Self> {
        let package = Self::package(&files).ok_or_else(|| WieError::FatalError("No application module in the archive".into()))?;
        let class_id = package.information.applet_class().unwrap_or_default();
        let (id, module_name) = (package.id.clone(), package.module_name.clone());
        // Paths a module uses are relative to the directory its code is in.
        let directory = module_name.rsplit_once('/').map(|x| format!("{}/", x.0)).unwrap_or_default();
        tracing::info!(
            "Loading BREW module {module_name}, applet {class_id:#x}, {} extension classes",
            package.extensions.len()
        );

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
        brew.state.lock().extensions = package.extensions.into_iter().map(|x| (x.0, Arc::new(x.1))).collect();
        let module = package.module.clone();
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
        // A handset has its boot ROM at the bottom of memory, so a module that reads through a
        // null pointer or an unrelocated address gets a value instead of a fault, and writes
        // there do nothing. Several modules only work because of that.
        core.map(0, MODULE_BASE - 0x1000)?;

        let shell = brew.new_object(core, Interface::Shell, 8)?;
        let display = create_display(core, brew)?;
        {
            let mut state = brew.state.lock();
            state.shell = shell;
            state.display = display;
        }
        let module = brew.load_module(core, &module).await?;
        let output = alloc(core, 4)?;

        // The module object's third method creates the applet.
        write_generic(core, output, 0u32)?;
        brew.state.lock().applet_slot = output;
        let status = brew.module_create(core, module, class_id, output).await?;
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

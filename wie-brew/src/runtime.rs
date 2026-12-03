//! The platform a module sees: a table of helper functions and objects it calls through
//! function tables.

mod bitmap;
mod controls;
mod display;
mod file;
mod graphics;
mod helpers;
mod image;
mod memory;
mod names;
mod network;
mod shell;
mod sound;
mod telephony;
mod text;

use alloc::{collections::BTreeMap, format, string::String, sync::Arc, vec::Vec};

use spin::Mutex;

use wie_backend::System;
use wie_core_arm::{ArmCore, JumpTo, ResultWriter, SvcId};
use wie_util::{Result, WieError, read_generic, write_generic};

use crate::resource::ResourceFile;

pub use self::{
    display::create as create_display,
    memory::{alloc, free},
    shell::run,
};

const SVC_HELPER: u32 = 1;
const SVC_INTERFACE: u32 = 2;
const SVC_CANCEL: u32 = 3;
/// The debugger call number of the ARM toolchain. Modules built with debug output left in
/// make it, and a handset with no debugger attached carried on.
const SVC_SEMIHOSTING: u32 = 0xab;

/// Where the first module is loaded. The two words before a module hold the helper table's
/// version and address.
pub const MODULE_BASE: u32 = 0x0010_0000;
const HELPER_VERSION: u32 = 0x0001_0000;

/// Where function tables are kept.
const TABLES_BASE: u32 = 0x3000_0000;
const TABLES_SIZE: u32 = 0x1_0000;

pub const SUCCESS: u32 = 0;
pub const EFAILED: u32 = 1;
pub const ECLASSNOTSUPPORT: u32 = 3;
pub const EBADPARM: u32 = 14;
pub const EUNSUPPORTED: u32 = 20;

/// The interfaces the platform implements. A function table entry is the interface and the
/// method's index in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Interface {
    Shell = 1,
    Display,
    FileMgr,
    File,
    Image,
    Bitmap,
    Heap,
    SoundPlayer,
    Sound,
    MemAStream,
    Graphics,
    License,
    MenuCtl,
    TextCtl,
    Static,
    NetMgr,
    Socket,
    UnzipAStream,
    Tapi,
    DbMgr,
    Database,
    DbRecord,
    Sprite,
    Transform,
    Font,
    Dialog,
    Subscriber,
    CarrierSocket,
}

impl Interface {
    const ALL: [Interface; 28] = [
        Self::Shell,
        Self::Display,
        Self::FileMgr,
        Self::File,
        Self::Image,
        Self::Bitmap,
        Self::Heap,
        Self::SoundPlayer,
        Self::Sound,
        Self::MemAStream,
        Self::Graphics,
        Self::License,
        Self::MenuCtl,
        Self::TextCtl,
        Self::Static,
        Self::NetMgr,
        Self::Socket,
        Self::UnzipAStream,
        Self::Tapi,
        Self::DbMgr,
        Self::Database,
        Self::DbRecord,
        Self::Sprite,
        Self::Transform,
        Self::Font,
        Self::Dialog,
        Self::Subscriber,
        Self::CarrierSocket,
    ];

    fn from_raw(raw: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|x| *x as u32 == raw)
    }

    pub fn methods(self) -> &'static [&'static str] {
        match self {
            Self::Shell => names::SHELL,
            Self::Display => names::DISPLAY,
            Self::FileMgr => names::FILE_MGR,
            Self::File => names::FILE,
            Self::Image => names::IMAGE,
            Self::Bitmap => names::BITMAP,
            Self::Heap => names::HEAP,
            Self::SoundPlayer => names::SOUND_PLAYER,
            Self::Sound => names::SOUND,
            Self::MemAStream => names::MEM_ASTREAM,
            Self::Graphics => names::GRAPHICS,
            Self::License => names::LICENSE,
            Self::MenuCtl => names::MENU_CTL,
            Self::TextCtl => names::TEXT_CTL,
            Self::Static => names::STATIC,
            Self::NetMgr => names::NET_MGR,
            Self::Socket => names::SOCKET,
            Self::UnzipAStream => names::UNZIP_ASTREAM,
            Self::Tapi => names::TAPI,
            Self::DbMgr => names::DB_MGR,
            Self::Database => names::DATABASE,
            Self::DbRecord => names::DB_RECORD,
            Self::Sprite => names::SPRITE,
            Self::Transform => names::TRANSFORM,
            Self::Font => names::FONT,
            Self::Dialog => names::DIALOG,
            Self::Subscriber => &["AddRef", "Release", "GetInfo"],
            Self::CarrierSocket => &["AddRef", "Release", "Attach"],
        }
    }
}

/// Timer functions below this are the platform's own work, not addresses in the module.
pub const TIMER_HOST: u32 = 16;
pub const TIMER_ANIMATE: u32 = 0;
pub const TIMER_IMAGE_READY: u32 = 1;
pub const TIMER_SOUND_DONE: u32 = 2;
pub const TIMER_CONNECT: u32 = 3;

/// A function the module asked to be called later.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Timer {
    pub due: u64,
    pub function: u32,
    pub user: u32,
}

pub struct State {
    pub class_id: u32,
    /// Where the module stores the applet it creates. The applet is current from the moment the
    /// module writes it there, before creation returns.
    pub applet_slot: u32,
    pub shell: u32,
    pub display: u32,
    pub screen: u32,
    pub timers: Vec<Timer>,
    /// Callback records waiting for the next turn of the event loop.
    pub resumes: Vec<u32>,
    /// Events posted for delivery after the current one.
    pub posted: Vec<[u32; 3]>,
    pub resources: BTreeMap<String, Option<Arc<ResourceFile>>>,
    pub files: BTreeMap<String, String>,
    /// Packaged files the module deleted. The package still holds them, so the deletion is kept
    /// in a ledger file and they stay gone on later runs.
    pub removed: Vec<String>,
    pub closing: bool,
    /// A message box is up: the next select or clear key dismisses it.
    pub message_box: bool,
    pub started: u64,
    vtables: BTreeMap<Interface, u32>,
    next_table: u32,
    helpers: u32,
    next_module: u32,
    /// Extension modules of the package by the class they export, and the loaded ones' module objects.
    pub extensions: Vec<(u32, Arc<Vec<u8>>)>,
    pub loaded_extensions: BTreeMap<u32, u32>,
    pub cancel_stub: u32,
    pub sound: sound::SoundState,
    warned: BTreeMap<(u32, u32), ()>,
    heap_damaged: bool,
}

#[derive(Clone)]
pub struct Brew {
    pub system: System,
    pub state: Arc<Mutex<State>>,
}

impl Brew {
    pub fn new(system: &System, class_id: u32, files: BTreeMap<String, String>) -> Self {
        let started = system.platform().now().raw();
        Self {
            system: system.clone(),
            state: Arc::new(Mutex::new(State {
                class_id,
                applet_slot: 0,
                shell: 0,
                display: 0,
                screen: 0,
                timers: Vec::new(),
                resumes: Vec::new(),
                posted: Vec::new(),
                resources: BTreeMap::new(),
                files,
                removed: Vec::new(),
                closing: false,
                message_box: false,
                started,
                vtables: BTreeMap::new(),
                next_table: TABLES_BASE,
                helpers: 0,
                next_module: MODULE_BASE,
                extensions: Vec::new(),
                loaded_extensions: BTreeMap::new(),
                cancel_stub: 0,
                sound: sound::SoundState::default(),
                warned: BTreeMap::new(),
                heap_damaged: false,
            })),
        }
    }

    pub fn register(&self, core: &mut ArmCore) -> Result<()> {
        core.map(TABLES_BASE, TABLES_SIZE)?;
        memory::init(core)?;
        core.register_svc_handler(SVC_HELPER, helpers::handle, self)?;
        core.register_svc_handler(SVC_INTERFACE, handle_interface, self)?;
        core.register_svc_handler(SVC_CANCEL, shell::handle_cancel, self)?;
        core.register_svc_handler(SVC_SEMIHOSTING, handle_semihosting, self)?;
        let cancel_stub = core.make_svc_stub(SVC_CANCEL, 0u32)?;
        self.state.lock().cancel_stub = cancel_stub;
        Ok(())
    }

    /// Loads a module and returns the module object its entry point creates.
    pub async fn load_module(&self, core: &mut ArmCore, module: &[u8]) -> Result<u32> {
        let helpers = self.state.lock().helpers;
        let helpers = if helpers == 0 {
            let helpers = self.helper_table(core)?;
            self.state.lock().helpers = helpers;
            helpers
        } else {
            helpers
        };
        let base = {
            let mut state = self.state.lock();
            let base = state.next_module;
            state.next_module = (base + module.len() as u32 + 0x1_1fff) & !0xffff;
            base
        };

        let mut image = alloc::vec![0u8; 0x1000];
        image[0xff8..0xffc].copy_from_slice(&HELPER_VERSION.to_le_bytes());
        image[0xffc..].copy_from_slice(&helpers.to_le_bytes());
        image.extend_from_slice(module);
        core.load(&image, base - 0x1000, image.len())?;
        core.prepare_execution().await?;

        let shell = self.state.lock().shell;
        let output = alloc(core, 4)?;
        let status: u32 = core.run_function(base, &[shell, helpers, output]).await?;
        let object: u32 = read_generic(core, output)?;
        free(core, output)?;
        if status != 0 || object == 0 {
            return Err(WieError::FatalError(format!("The module at {base:#x} did not load: error {status}")));
        }
        Ok(object)
    }

    /// Asks a module object for an instance of a class, written to `output`.
    pub async fn module_create(&self, core: &mut ArmCore, module: u32, class: u32, output: u32) -> Result<u32> {
        let shell = self.state.lock().shell;
        let table: u32 = read_generic(core, module)?;
        let create: u32 = read_generic(core, table + 8)?;
        core.run_function(create, &[module, shell, class, output]).await
    }

    /// Reserves a function table of `count` entries. Tables live apart from the heap, as a
    /// handset's are in its ROM: modules that probe an object for pointers into the heap must not
    /// find its function table among them.
    fn table(&self, count: u32) -> u32 {
        let mut state = self.state.lock();
        let table = state.next_table;
        state.next_table += count * 4;
        table
    }

    /// The table of helper functions a module finds just before its first instruction.
    fn helper_table(&self, core: &mut ArmCore) -> Result<u32> {
        // Past the named entries a newer module may look for more; they answer as unknown helpers.
        let count = names::HELPERS.len() as u32 + 32;
        let table = self.table(count);
        for index in 0..count {
            let stub = core.make_svc_stub(SVC_HELPER, index)?;
            write_generic(core, table + index * 4, stub)?;
        }
        Ok(table)
    }

    fn vtable(&self, core: &mut ArmCore, interface: Interface) -> Result<u32> {
        if let Some(table) = self.state.lock().vtables.get(&interface) {
            return Ok(*table);
        }
        let count = interface.methods().len() as u32 + 16;
        let table = self.table(count);
        for index in 0..count {
            let stub = core.make_svc_stub(SVC_INTERFACE, (interface as u32) << 8 | index)?;
            write_generic(core, table + index * 4, stub)?;
        }
        self.state.lock().vtables.insert(interface, table);
        Ok(table)
    }

    /// Allocates a zeroed object of `size` bytes whose first word is the interface's function table.
    pub fn new_object(&self, core: &mut ArmCore, interface: Interface, size: u32) -> Result<u32> {
        let table = self.vtable(core, interface)?;
        let object = alloc(core, size.max(8))?;
        write_generic(core, object, table)?;
        write_generic(core, object + 4, 1u32)?;
        Ok(object)
    }

    /// The interface an object pointer belongs to, if it is one of the platform's objects.
    pub fn interface_of(&self, core: &ArmCore, object: u32) -> Option<Interface> {
        if object == 0 {
            return None;
        }
        let table: u32 = read_generic(core, object).ok()?;
        self.state.lock().vtables.iter().find(|x| *x.1 == table).map(|x| *x.0)
    }

    pub fn screen_size(&self) -> (u32, u32) {
        let screen = self.system.platform().screen();
        (screen.width(), screen.height())
    }

    /// While tracing, reports the first call after which the heap is found damaged.
    pub fn check_heap(&self, core: &ArmCore, call: impl Fn() -> String) {
        if tracing::enabled!(tracing::Level::TRACE)
            && !self.state.lock().heap_damaged
            && let Some(block) = memory::first_damage(core)
        {
            self.state.lock().heap_damaged = true;
            let lr = core.read_pc_lr().map(|x| x.1).unwrap_or(0);
            tracing::error!("The heap is damaged at {block:#x} after {} from {lr:#x}", call());
        }
    }

    /// The running applet.
    pub fn applet(&self, core: &ArmCore) -> u32 {
        let slot = self.state.lock().applet_slot;
        if slot == 0 { 0 } else { read_generic(core, slot).unwrap_or(0) }
    }

    pub fn now(&self) -> u64 {
        self.system.platform().now().raw()
    }

    /// Reports a call nothing implements, once per call site kind.
    pub fn stub(&self, group: u32, index: u32, name: &str, core: &ArmCore) {
        if self.state.lock().warned.insert((group, index), ()).is_none() {
            let arguments = (0..4)
                .map(|x| format!("{:#x}", core.read_param(x).unwrap_or(0)))
                .collect::<Vec<_>>()
                .join(", ");
            let lr = core.read_pc_lr().map(|x| x.1).unwrap_or(0);
            tracing::warn!("stub {name}({arguments}) from {lr:#x}");
        }
    }
}

/// The reference count every platform object keeps in its second word.
pub fn add_ref(core: &mut ArmCore, object: u32) -> Result<u32> {
    let count: u32 = read_generic(core, object + 4)?;
    write_generic(core, object + 4, count + 1)?;
    Ok(count + 1)
}

/// Drops a reference and says whether it was the last.
pub fn release(core: &mut ArmCore, object: u32) -> Result<u32> {
    let count: u32 = read_generic(core, object + 4)?;
    let count = count.saturating_sub(1);
    write_generic(core, object + 4, count)?;
    Ok(count)
}

async fn handle_interface(core: &mut ArmCore, brew: &mut Brew, id: SvcId) -> Result<()> {
    let (_, lr) = core.read_pc_lr()?;
    let method = id.0 & 0xff;
    let interface = Interface::from_raw(id.0 >> 8).ok_or_else(|| WieError::FatalError(format!("Unknown interface call {:#x}", id.0)))?;

    tracing::trace!("{interface:?} method {method} from {lr:#x}");

    let result = match interface {
        Interface::Shell => shell::call(core, brew, method).await?,
        Interface::Display => display::call(core, brew, method).await?,
        Interface::Bitmap => bitmap::call(core, brew, method).await?,
        Interface::FileMgr => file::call_manager(core, brew, method).await?,
        Interface::File => file::call_file(core, brew, method).await?,
        Interface::MemAStream => file::call_memory_stream(core, brew, method).await?,
        Interface::Image => image::call(core, brew, method).await?,
        Interface::MenuCtl | Interface::TextCtl | Interface::Static => controls::call(core, brew, interface, method).await?,
        Interface::Graphics => graphics::call(core, brew, method).await?,
        Interface::Heap => memory::call_heap(core, brew, method).await?,
        Interface::SoundPlayer => sound::call_player(core, brew, method).await?,
        Interface::Sound => sound::call_sound(core, brew, method).await?,
        Interface::Tapi => telephony::call_tapi(core, brew, method).await?,
        Interface::License => telephony::call_license(core, brew, method).await?,
        Interface::NetMgr => network::call_manager(core, brew, method).await?,
        Interface::Socket => network::call_socket(core, brew, method).await?,
        Interface::Subscriber => telephony::call_subscriber(core, brew, method).await?,
        _ => generic(core, brew, interface, method)?,
    };

    brew.check_heap(core, || format!("{interface:?} method {method}"));
    result.write(core, lr)
}

async fn handle_semihosting(core: &mut ArmCore, _brew: &mut Brew, _id: SvcId) -> Result<JumpTo> {
    let context = core.save_context();
    tracing::debug!("debugger call {:#x}({:#x}) at {:#x}", context.r0, context.r1, context.pc);
    // Execution goes on after the call, in the instruction set it was made from.
    Ok(JumpTo(context.pc | (context.cpsr >> 5 & 1)))
}

/// What an interface without an implementation answers: reference counting works and everything
/// else returns zero.
pub fn generic(core: &mut ArmCore, brew: &Brew, interface: Interface, method: u32) -> Result<u32> {
    let object = core.read_param(0)?;
    match method {
        0 => add_ref(core, object),
        1 => release(core, object),
        _ => {
            let name = interface.methods().get(method as usize).copied().unwrap_or("?");
            brew.stub(interface as u32, method, &format!("{interface:?}::{name}"), core);
            Ok(0)
        }
    }
}

use alloc::{
    borrow::ToOwned,
    boxed::Box,
    collections::{BTreeMap, VecDeque},
    format,
    string::String,
    vec::Vec,
};
use core::{
    future::Future,
    pin::pin,
    task::{Context, Poll, Waker},
};

use wie_backend::{
    AudioHandle, DefaultTaskRunner, Emulator, Event, KeyCode, Platform, System,
    canvas::{ArgbPixel, VecImageBuffer},
};
use wie_util::{Result, WieError};

use crate::{
    graphics::Graphics,
    host::Host,
    module::{Entry, Module},
    services::{Random, Request, Timer},
    text::{TextRenderer, TextStyle},
    vm::Vm,
};

const SCREEN_WIDTH: i32 = 128;
const SCREEN_HEIGHT: i32 = 160;
/// How a handset started a script on its own.
const STANDALONE: u8 = 2;
const SAVED_PATH: &str = "nv/data";
/// Where the header keeps the title, up to the event entries.
const TITLE: usize = 0x0a;
const ENTRIES: usize = 0x1c;

/// System variables.
const EVENT_ARGUMENT: usize = 0;
const TIMER_TICKS: usize = 3;
const PLATFORM_NAME: &[u8] = b"EMULATOR GVM2X\0";
const PLATFORM_VERSION: i16 = 0x3009;

/// Display levels of the three red and green bits and the two blue bits.
const LEVELS_8: [u8; 8] = [0, 64, 128, 160, 192, 224, 240, 255];
const LEVELS_4: [u8; 4] = [0, 128, 192, 255];

/// Runs a future the platform completes at once, such as a file read.
fn ready<T>(future: impl Future<Output = T>) -> Option<T> {
    let mut future = pin!(future);
    match future.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => Some(value),
        Poll::Pending => None,
    }
}

fn key_code(key: KeyCode) -> Option<i16> {
    Some(match key {
        KeyCode::NUM0 => 0,
        KeyCode::NUM1 => 1,
        KeyCode::NUM2 => 2,
        KeyCode::NUM3 => 3,
        KeyCode::NUM4 => 4,
        KeyCode::NUM5 => 5,
        KeyCode::NUM6 => 6,
        KeyCode::NUM7 => 7,
        KeyCode::NUM8 => 8,
        KeyCode::NUM9 => 9,
        KeyCode::STAR => 0x0a,
        KeyCode::HASH => 0x0b,
        KeyCode::CLEAR => 0x0c,
        KeyCode::LEFT_SOFT_KEY | KeyCode::CALL => 0x0d,
        KeyCode::RIGHT_SOFT_KEY => 0x0e,
        KeyCode::LEFT => 0x10,
        KeyCode::RIGHT => 0x11,
        KeyCode::UP => 0x12,
        KeyCode::DOWN => 0x13,
        KeyCode::OK => 0x14,
        _ => return None,
    })
}

/// A GVM script (`.sgs`): a bytecode program the handset interprets.
pub struct GvmEmulator {
    system: System,
    module: Module,
    host: Host,
    keys: VecDeque<i16>,
    started: bool,
    stopped: bool,
    /// A fault not yet reported to the front end.
    fault: Option<String>,
    sound: Option<AudioHandle>,
}

impl GvmEmulator {
    pub fn loadable_archive(files: &BTreeMap<String, Vec<u8>>) -> bool {
        Self::script(files).is_some()
    }

    /// The title the script's header carries, in EUC-KR.
    pub fn archive_title(files: &BTreeMap<String, Vec<u8>>) -> Option<Vec<u8>> {
        let (_, script) = Self::script(files)?;
        let field = script.get(TITLE..ENTRIES)?;
        let end = field.iter().position(|&x| x == 0).unwrap_or(field.len());
        (end > 0).then(|| field[..end].to_vec())
    }

    fn script(files: &BTreeMap<String, Vec<u8>>) -> Option<(&String, &Vec<u8>)> {
        files.iter().find(|(name, _)| name.to_ascii_lowercase().ends_with(".sgs"))
    }

    pub fn from_archive(platform: Box<dyn Platform>, files: BTreeMap<String, Vec<u8>>) -> Result<Self> {
        let (name, script) = Self::script(&files).ok_or_else(|| WieError::FatalError("No .sgs script".into()))?;
        let stem = name.rsplit('/').next().unwrap_or(name);
        let id = stem.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(stem).to_owned();
        let module = Module::load(script)?;
        tracing::info!(
            "Loading GVM script {id}: {} variables, {} resources",
            module.variables.len(),
            module.resources.len()
        );

        let system = System::new(platform, &id, &id, DefaultTaskRunner);
        system.platform().screen().resize(SCREEN_WIDTH as u32, SCREEN_HEIGHT as u32)?;
        let font = system.platform().font().clone();
        let now = system.platform().now().raw();

        let mut saved = alloc::vec![0u8; crate::services::SAVED_WORDS * 2];
        if let Some(Some(read)) = ready(system.filesystem().read(SAVED_PATH, 0, saved.len(), &mut saved)) {
            saved[read..].fill(0);
        }

        let host = Host {
            graphics: Graphics::new(SCREEN_WIDTH, SCREEN_HEIGHT),
            text: TextRenderer::new(font),
            text_style: TextStyle::default(),
            presented: None,
            timers: [Timer::default(); 3],
            random: Random::new((now / 1000 % 60) as u32),
            mode: STANDALONE,
            now,
            wall_clock: now,
            saved,
            save_requested: false,
            sounds: Vec::new(),
            stop_sound: false,
            vibration: None,
            request: None,
        };

        let mut result = Self {
            system,
            module,
            host,
            keys: VecDeque::new(),
            started: false,
            stopped: false,
            fault: None,
            sound: None,
        };
        result.initialize_variables();
        Ok(result)
    }

    fn set_variable(&mut self, variable: usize, index: usize, value: i16) {
        if let Some(entry) = self.module.variables.get(variable).copied()
            && index < entry.count.max(1) as usize
        {
            let location = entry.location.add(index * 2);
            if self.module.holds_word(location) {
                self.module.write_word(location, value);
            }
        }
    }

    fn variable(&self, variable: usize) -> i16 {
        self.module
            .variables
            .get(variable)
            .map(|entry| self.module.read_word(entry.location))
            .unwrap_or(0)
    }

    fn initialize_variables(&mut self) {
        let values: [(usize, i16); 9] = [
            (EVENT_ARGUMENT, 0),
            (1, SCREEN_WIDTH as i16),
            (2, SCREEN_HEIGHT as i16),
            (3, 0),
            (4, 0),
            (5, 0),
            (6, 0),
            (9, 0),
            (10, 0),
        ];
        for (variable, value) in values {
            self.set_variable(variable, 0, value);
        }
        for (index, pair) in PLATFORM_NAME.chunks(2).enumerate() {
            let word = i16::from_le_bytes([pair[0], pair.get(1).copied().unwrap_or(0)]);
            self.set_variable(8, index, word);
        }
        self.set_variable(15, 0, PLATFORM_VERSION);
    }

    fn run(&mut self, entry: Entry, argument: i16) {
        if self.stopped {
            return;
        }
        self.set_variable(EVENT_ARGUMENT, 0, argument);
        let start = self.module.entry(entry);
        if let Err(fault) = Vm::run(&mut self.module, &mut self.host, start) {
            let message = format!(
                "GVM script stopped: error {} at {:#x} (opcode {:#x}) in {entry:?}",
                fault.code, fault.pc, fault.opcode
            );
            tracing::error!("{message}");
            self.fault = Some(message);
            self.stopped = true;
        }
        self.after_event();
    }

    fn fire_timer(&mut self, id: usize) {
        let timer = &mut self.host.timers[id];
        if timer.repeat && timer.period >= 10 {
            let period = timer.period as u64;
            let next = timer.due.unwrap_or(self.host.now) + period;
            timer.due = Some(if next <= self.host.now { self.host.now + period } else { next });
        } else {
            timer.due = None;
            timer.period = 0;
        }
        if id == 0 {
            let ticks = (self.variable(TIMER_TICKS) as i32 + 1) % 5040;
            self.set_variable(3, 0, ticks as i16);
            self.set_variable(4, 0, (ticks % 2) as i16);
            self.set_variable(5, 0, (ticks % 3) as i16);
            self.set_variable(6, 0, (ticks % 6) as i16);
        }
        let phase = self.variable(6);
        self.host.graphics.set_phase(phase.rem_euclid(6) as u8);
        self.run(Entry::Timer, id as i16);
    }

    /// Acts on what the event asked of the host.
    fn after_event(&mut self) {
        let platform = self.system.platform();
        if let Some(frame) = self.host.presented.take() {
            let pixels: Vec<u32> = frame
                .iter()
                .map(|&value| {
                    let (red, green, blue) = (
                        LEVELS_8[(value >> 5) as usize],
                        LEVELS_8[((value >> 2) & 7) as usize],
                        LEVELS_4[(value & 3) as usize],
                    );
                    0xff00_0000 | (red as u32) << 16 | (green as u32) << 8 | blue as u32
                })
                .collect();
            let image = VecImageBuffer::<ArgbPixel>::from_raw(SCREEN_WIDTH as u32, SCREEN_HEIGHT as u32, pixels);
            platform.screen().paint(&image);
        }
        if let Some(duration) = self.host.vibration.take() {
            platform.vibrate(duration, 0xff);
        }
        if self.host.save_requested {
            self.host.save_requested = false;
            let saved = self.host.saved.clone();
            let _ = ready(self.system.filesystem().write(SAVED_PATH, 0, &saved));
        }
        if self.host.stop_sound {
            self.host.stop_sound = false;
            if let Some(handle) = self.sound.take() {
                self.system.audio().stop(handle);
            }
        }
        for data in core::mem::take(&mut self.host.sounds) {
            self.play(&data);
        }
        if let Some(request) = self.host.request.take() {
            match request {
                Request::Exit => {
                    self.stopped = true;
                    self.system.platform().exit();
                }
                Request::SystemEvent(code) => {
                    self.run(Entry::System, code);
                    if code <= 2 || code >= 9 {
                        let now = self.host.now;
                        for timer in self.host.timers.iter_mut() {
                            if timer.period >= 10 && timer.due.is_none() {
                                timer.due = Some(now + timer.period as u64);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Plays a sound resource: a format byte, a parameter byte whose top bit asks for repeating,
    /// then the data. Only SMAF (format 2) is played.
    fn play(&mut self, data: &[u8]) {
        let [format, parameter, payload @ ..] = data else { return };
        if *format != 2 {
            tracing::warn!("Unsupported GVM sound format {format}");
            return;
        }
        let mut audio = self.system.audio();
        if let Some(handle) = self.sound.take() {
            audio.stop(handle);
        }
        match audio.load_smaf(payload) {
            Ok(handle) => {
                let _ = audio.play(handle, parameter & 0x80 != 0);
                self.sound = Some(handle);
            }
            Err(error) => tracing::warn!("Unplayable GVM sound: {error:?}"),
        }
    }
}

impl Emulator for GvmEmulator {
    fn handle_event(&mut self, event: Event) {
        if let Event::Keydown(key) = event
            && let Some(code) = key_code(key)
        {
            self.keys.push_back(code);
        }
    }

    fn tick(&mut self) -> Result<()> {
        let now = self.system.platform().now().raw();
        self.host.now = now;
        self.host.wall_clock = now;
        if !self.started {
            self.started = true;
            self.run(Entry::Start, STANDALONE as i16);
        }
        while let Some(code) = self.keys.pop_front() {
            self.run(Entry::Key, code);
        }
        for id in 0..3 {
            if self.host.timers[id].due.is_some_and(|due| due <= now) {
                self.fire_timer(id);
            }
        }
        if let Some(fault) = self.fault.take() {
            return Err(WieError::FatalError(fault));
        }
        self.system.tick()
    }

    fn is_preparing(&self) -> bool {
        false
    }
}

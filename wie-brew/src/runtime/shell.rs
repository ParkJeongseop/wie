//! The shell: object creation, resources, timers, events, and the loop that feeds the applet.

use alloc::{
    format,
    string::{String, ToString},
    sync::Arc,
    vec::Vec,
};

use wie_backend::{Event, KeyCode};
use wie_core_arm::{ArmCore, ResultWriter, SvcId};
use wie_util::{ByteWrite, Result, read_generic, write_generic};

use crate::{
    encoding::decode,
    resource::{ResourceFile, TYPE_IMAGE},
};

use super::{
    Brew, ECLASSNOTSUPPORT, EFAILED, Interface, SUCCESS, TIMER_ANIMATE, TIMER_CONNECT, TIMER_HOST, TIMER_IMAGE_READY, TIMER_SOUND_DONE, Timer,
    add_ref, alloc, bitmap, controls, display,
    file::normalize,
    free, image,
    memory::{read, read_string, read_wide, write_wide},
    names, network, release, sound,
};

const EVENT_START: u32 = 0;
const EVENT_STOP: u32 = 1;
const EVENT_KEY: u32 = 0x100;
const EVENT_KEY_PRESS: u32 = 0x101;
const EVENT_KEY_RELEASE: u32 = 0x102;
const EVENT_DIALOG_END: u32 = 0x302;

const CLASS_SHELL: u32 = 0x0100_1000;
const CLASS_DISPLAY: u32 = 0x0100_1001;
const CLASS_HEAP: u32 = 0x0100_1002;
const CLASS_FILEMGR: u32 = 0x0100_1003;
const CLASS_BITMAP: u32 = 0x0100_1021;
const HANDLER_VIEWER: u32 = 0;
const HANDLER_SOUND: u32 = 1;

/// Sent with a flag asking for delivery after the current event.
const EVENT_ASYNC: u32 = 0x1;

/// Offsets in a callback record: who cancels it, and what to call.
const CALLBACK_CANCEL: u32 = 8;
const CALLBACK_NOTIFY: u32 = 16;

/// How long the loop rests when nothing is due.
const IDLE: u64 = 10;

fn key_code(key: KeyCode) -> Option<u32> {
    Some(match key {
        KeyCode::NUM0 => 0xe021,
        KeyCode::NUM1 => 0xe022,
        KeyCode::NUM2 => 0xe023,
        KeyCode::NUM3 => 0xe024,
        KeyCode::NUM4 => 0xe025,
        KeyCode::NUM5 => 0xe026,
        KeyCode::NUM6 => 0xe027,
        KeyCode::NUM7 => 0xe028,
        KeyCode::NUM8 => 0xe029,
        KeyCode::NUM9 => 0xe02a,
        KeyCode::STAR => 0xe02b,
        KeyCode::HASH => 0xe02c,
        KeyCode::HANGUP => 0xe02e,
        KeyCode::CALL => 0xe02f,
        KeyCode::CLEAR => 0xe030,
        KeyCode::UP => 0xe031,
        KeyCode::DOWN => 0xe032,
        KeyCode::LEFT => 0xe033,
        KeyCode::RIGHT => 0xe034,
        KeyCode::OK => 0xe035,
        KeyCode::LEFT_SOFT_KEY => 0xe036,
        KeyCode::RIGHT_SOFT_KEY => 0xe037,
        _ => return None,
    })
}

/// The class of object an interface class identifier creates.
fn class_interface(class: u32) -> Option<(Interface, u32)> {
    Some(match class {
        CLASS_HEAP => (Interface::Heap, 8),
        CLASS_FILEMGR => (Interface::FileMgr, 20),
        0x0100_2000 => (Interface::SoundPlayer, 28),
        0x0100_100b | 0x0100_1056 => (Interface::Sound, 16),
        0x0100_100c => (Interface::MemAStream, 20),
        0x0100_2001 => (Interface::Graphics, 64),
        0x0100_100f => (Interface::License, 8),
        0x0100_1005 | 0x0100_102e | 0x0100_1105 => (Interface::NetMgr, 16),
        0x0100_1007 => (Interface::Tapi, 16),
        0x0100_1008 => (Interface::DbMgr, 16),
        0x0100_1014 => (Interface::UnzipAStream, 24),
        0x0100_1028 => (Interface::Sprite, 32),
        0x0100_1029 => (Interface::Transform, 16),
        0x0100_3000..=0x0100_3003 => (Interface::MenuCtl, 64),
        0x0100_3009 => (Interface::TextCtl, 64),
        // Date and time controls: present, and inert.
        0x0100_3004..=0x0100_3008 | 0x0100_300a | 0x0100_300b => (Interface::Dialog, 64),
        0x0100_100a => (Interface::Static, 64),
        0x0180_00fe => (Interface::Subscriber, 8),
        // The carrier's companion to a socket; modules hand it the socket they opened.
        0x0180_00fc => (Interface::CarrierSocket, 8),
        _ => return None,
    })
}

impl Brew {
    /// The resource file a module names, parsed once.
    pub async fn resources(&self, name: &str) -> Option<Arc<ResourceFile>> {
        if let Some(cached) = self.state.lock().resources.get(name) {
            return cached.clone();
        }
        let parsed = match self.read_file(name).await {
            Some(data) => ResourceFile::parse(data).map(Arc::new),
            None => None,
        };
        if parsed.is_none() {
            tracing::warn!("No resource file {name}");
        }
        self.state.lock().resources.insert(name.to_string(), parsed.clone());
        parsed
    }
}

/// Calls the applet's event handler.
pub async fn send_event(core: &mut ArmCore, brew: &Brew, event: u32, word: u32, long: u32) -> Result<u32> {
    let applet = brew.applet(core);
    if applet == 0 {
        return Ok(0);
    }
    let table: u32 = read_generic(core, applet)?;
    let handler: u32 = read_generic(core, table + 8)?;
    tracing::debug!("event {event:#x}({word:#x}, {long:#x})");
    let handled: u32 = core.run_function(handler, &[applet, event, word, long]).await?;
    Ok(handled & 0xff)
}

async fn create_instance(core: &mut ArmCore, brew: &Brew, class: u32, output: u32) -> Result<u32> {
    let object = match class {
        CLASS_SHELL => brew.state.lock().shell,
        CLASS_DISPLAY => {
            let display = brew.state.lock().display;
            add_ref(core, display)?;
            display
        }
        0x0100_4001..=0x0100_4006 => image::create(core, brew, &[])?,
        _ => match class_interface(class) {
            Some((interface, size)) => {
                let object = brew.new_object(core, interface, size)?;
                if matches!(interface, Interface::MenuCtl | Interface::TextCtl | Interface::Static) {
                    controls::created(core, object, class)?;
                }
                object
            }
            None => {
                // A class an extension module of the package exports: load the module once and
                // let it create the object.
                let extension = brew.state.lock().extensions.iter().find(|x| x.0 == class).map(|x| x.1.clone());
                if let Some(data) = extension {
                    let loaded = brew.state.lock().loaded_extensions.get(&class).copied();
                    let module = match loaded {
                        Some(module) => module,
                        None => {
                            let module = brew.load_module(core, &data).await?;
                            brew.state.lock().loaded_extensions.insert(class, module);
                            module
                        }
                    };
                    return brew.module_create(core, module, class, output).await;
                }
                tracing::warn!("IShell::CreateInstance: class {class:#x} is not supported");
                write_generic(core, output, 0u32)?;
                return Ok(ECLASSNOTSUPPORT);
            }
        },
    };
    write_generic(core, output, object)?;
    Ok(SUCCESS)
}

fn device_info(core: &mut ArmCore, brew: &Brew, info: u32) -> Result<()> {
    let (width, height) = brew.screen_size();
    let size: u16 = read_generic(core, info + 44)?;
    core.write_bytes(info, &[0; 44])?;
    // The character set is KS C 5601.
    write_generic(core, info, [width as u16, height as u16, 0, 0, 4, 0xfe, 100, 16])?;
    write_generic(core, info + 20, 100u32)?;
    write_generic(core, info + 24, 0x80_0000u32)?;
    // Vibrator, MIDI and compact audio are present.
    write_generic(core, info + 28, 0b1100_0100u32)?;
    write_generic(core, info + 36, [0xe030u16, 0xe02e])?;
    write_generic(core, info + 40, 0x2020_6f6bu32)?;
    if size == 64 {
        write_generic(core, info + 48, [30_000u32, 0])?;
        write_generic(core, info + 56, 64u16)?;
        write_generic(core, info + 60, 0u32)?;
    }
    Ok(())
}

/// Sets or replaces the timer for a function and user value.
fn set_timer(core: &mut ArmCore, brew: &Brew, delay: u32, function: u32, user: u32) -> Result<()> {
    let due = brew.now() + (delay as i32).max(0) as u64;
    let mut state = brew.state.lock();
    state.timers.retain(|x| !(x.function == function && x.user == user));
    state.timers.push(Timer { due, function, user });
    let cancel = state.cancel_stub;
    drop(state);
    // A timer given a callback record instead of a function can be cancelled through the record.
    if function == user && function != 0 {
        write_generic(core, function + CALLBACK_CANCEL, [cancel, 0])?;
    }
    Ok(())
}

async fn load_resource_object(core: &mut ArmCore, brew: &Brew, file: u32, id: u32, class: u32) -> Result<u32> {
    let name = normalize(&read_string(core, file)?);
    let data = if id == 0 {
        brew.read_file(&name).await
    } else {
        brew.resources(&name).await.and_then(|x| x.image(id as u16).map(|x| x.to_vec()))
    };
    let Some(data) = data else {
        tracing::warn!("IShell::LoadResObject({name}, {id}, {class:#x}): nothing there");
        return Ok(0);
    };
    match class {
        HANDLER_VIEWER | 0x0100_4001..=0x0100_4006 => image::create(core, brew, &data),
        HANDLER_SOUND => {
            let player = brew.new_object(core, Interface::SoundPlayer, 28)?;
            let buffer = alloc(core, data.len() as u32)?;
            core.write_bytes(buffer, &data)?;
            write_generic(core, player + 8, [2u32, buffer, data.len() as u32])?;
            Ok(player)
        }
        CLASS_BITMAP => match wie_backend::canvas::decode_image(&data) {
            Ok(decoded) => bitmap::from_image(core, brew, &*decoded),
            Err(_) => Ok(0),
        },
        _ => {
            tracing::warn!("IShell::LoadResObject: no handler {class:#x}");
            Ok(0)
        }
    }
}

pub async fn call(core: &mut ArmCore, brew: &mut Brew, method: u32) -> Result<u32> {
    let shell = core.read_param(0)?;
    let a: [u32; 5] = [
        core.read_param(1)?,
        core.read_param(2)?,
        core.read_param(3)?,
        core.read_param(4).unwrap_or(0),
        core.read_param(5).unwrap_or(0),
    ];
    let name = names::SHELL.get(method as usize).copied().unwrap_or("?");
    match name {
        "AddRef" => add_ref(core, shell),
        "Release" => release(core, shell),
        "CreateInstance" => {
            tracing::debug!("IShell::CreateInstance({:#x}, {:#x})", a[0], a[1]);
            create_instance(core, brew, a[0], a[1]).await
        }
        "GetDeviceInfo" => {
            tracing::debug!("IShell::GetDeviceInfo({:#x})", a[0]);
            device_info(core, brew, a[0])?;
            Ok(0)
        }
        "CloseApplet" => {
            tracing::debug!("IShell::CloseApplet({})", a[0]);
            brew.state.lock().closing = true;
            Ok(SUCCESS)
        }
        "ActiveApplet" => Ok(brew.state.lock().class_id),
        "QueryClass" => {
            let own = brew.state.lock().class_id;
            let known = a[0] == own || a[0] == CLASS_SHELL || a[0] == CLASS_DISPLAY || class_interface(a[0]).is_some();
            tracing::debug!("IShell::QueryClass({:#x}, {:#x}) -> {known}", a[0], a[1]);
            if a[0] == own && a[1] != 0 {
                core.write_bytes(a[1], &[0; 20])?;
                write_generic(core, a[1], own)?;
            }
            Ok(known as u32)
        }
        "GetHandler" => {
            let kind = String::from_utf8_lossy(&read_string(core, a[1])?).to_ascii_lowercase();
            tracing::debug!("IShell::GetHandler({:#x}, {kind})", a[0]);
            let kind = kind.rsplit(['/', '.']).next().unwrap_or_default();
            Ok(match (a[0], kind) {
                (HANDLER_VIEWER, "bmp") => 0x0100_4001,
                (HANDLER_VIEWER, "gif") => 0x0100_4003,
                (HANDLER_VIEWER, "png") => 0x0100_4004,
                (HANDLER_VIEWER, "jpeg" | "jpg") => 0x0100_4005,
                (HANDLER_SOUND, _) => 0x0100_2000,
                _ => 0,
            })
        }
        "SetTimer" => {
            tracing::debug!("IShell::SetTimer({}, {:#x}, {:#x})", a[0] as i32, a[1], a[2]);
            set_timer(core, brew, a[0], a[1], a[2])?;
            Ok(SUCCESS)
        }
        "CancelTimer" => {
            tracing::debug!("IShell::CancelTimer({:#x}, {:#x})", a[0], a[1]);
            brew.state
                .lock()
                .timers
                .retain(|x| x.function < TIMER_HOST || !(x.user == a[1] && (a[0] == 0 || x.function == a[0])));
            Ok(SUCCESS)
        }
        "GetTimerExpiration" => {
            let now = brew.now();
            let state = brew.state.lock();
            let timer = state.timers.iter().find(|x| x.function == a[0] && x.user == a[1]);
            Ok(timer.map(|x| x.due.saturating_sub(now) as u32).unwrap_or(0))
        }
        "LoadResString" => {
            let file = normalize(&read_string(core, a[0])?);
            let text = brew.resources(&file).await.and_then(|x| x.string(a[1] as u16));
            tracing::debug!(
                "IShell::LoadResString({file}, {}, {:#x}, {}) -> {:?}",
                a[1] & 0xffff,
                a[2],
                a[3],
                text.as_ref().map(|x| decode(x))
            );
            let Some(mut text) = text else {
                if a[3] >= 2 {
                    write_wide(core, a[2], &[])?;
                }
                return Ok(0);
            };
            text.truncate((a[3] as usize / 2).saturating_sub(1));
            if a[3] >= 2 {
                write_wide(core, a[2], &text)?;
            }
            Ok(text.len() as u32)
        }
        "LoadResData" | "LoadResDataEx" => {
            let file = normalize(&read_string(core, a[0])?);
            let (id, kind) = (a[1] as u16, a[2] as u16);
            let data = brew.resources(&file).await.and_then(|x| x.get(kind, id).map(|x| x.to_vec()));
            tracing::debug!("IShell::{name}({file}, {id}, {kind:#x}) -> {:?} bytes", data.as_ref().map(|x| x.len()));
            let Some(data) = data else {
                return Ok(0);
            };
            if name == "LoadResDataEx" {
                let (buffer, length) = (a[3], a[4]);
                if buffer == u32::MAX {
                    write_generic(core, length, data.len() as u32)?;
                    return Ok(0);
                }
                if buffer != 0 {
                    let room: u32 = read_generic(core, length)?;
                    let count = data.len().min(room as usize);
                    core.write_bytes(buffer, &data[..count])?;
                    write_generic(core, length, count as u32)?;
                    return Ok(buffer);
                }
                if length != 0 {
                    write_generic(core, length, data.len() as u32)?;
                }
            }
            let block = alloc(core, data.len() as u32)?;
            core.write_bytes(block, &data)?;
            Ok(block)
        }
        "LoadResObject" => {
            tracing::debug!("IShell::LoadResObject({:#x}, {}, {:#x})", a[0], a[1] & 0xffff, a[2]);
            load_resource_object(core, brew, a[0], a[1] & 0xffff, a[2]).await
        }
        "FreeResData" => {
            tracing::debug!("IShell::FreeResData({:#x})", a[0]);
            free(core, a[0])?;
            Ok(0)
        }
        "IsValidResource" => {
            let file = normalize(&read_string(core, a[0])?);
            let kind = if a[2] as u16 == 0 { TYPE_IMAGE } else { a[2] as u16 };
            let found = brew.resources(&file).await.is_some_and(|x| x.get(kind, a[1] as u16).is_some());
            Ok(found as u32)
        }
        "SendEvent" => {
            let (flags, class, event, word, long) = (a[0] & 0xffff, a[1], a[2] & 0xffff, a[3] & 0xffff, a[4]);
            tracing::debug!("IShell::SendEvent({flags:#x}, {class:#x}, {event:#x}, {word:#x}, {long:#x})");
            if flags & EVENT_ASYNC != 0 {
                brew.state.lock().posted.push([event, word, long]);
                Ok(1)
            } else {
                send_event(core, brew, event, word, long).await
            }
        }
        "Beep" => {
            tracing::debug!("IShell::Beep({}, {})", a[0], a[1]);
            Ok(1)
        }
        "GetPrefs" | "SetPrefs" => {
            let (version, buffer, size) = (a[1] & 0xffff, a[2], a[3] & 0xffff);
            let key = format!("prefs.{:08x}", a[0]);
            tracing::debug!("IShell::{name}({:#x}, {version}, {buffer:#x}, {size})", a[0]);
            if name == "SetPrefs" {
                let mut data = version.to_le_bytes().to_vec();
                data.extend(read(core, buffer, size)?);
                brew.system.filesystem().truncate(&key, 0).await;
                brew.system.filesystem().write(&key, 0, &data).await;
                Ok(SUCCESS)
            } else {
                match brew.read_file(&key).await {
                    Some(data) if data.len() >= 4 && data[..4] == version.to_le_bytes() => {
                        core.write_bytes(buffer, &data[4..data.len().min(4 + size as usize)])?;
                        Ok(SUCCESS)
                    }
                    _ => Ok(EFAILED),
                }
            }
        }
        "Resume" => {
            tracing::debug!("IShell::Resume({:#x})", a[0]);
            let cancel = brew.state.lock().cancel_stub;
            write_generic(core, a[0] + CALLBACK_CANCEL, [cancel, 0])?;
            let mut state = brew.state.lock();
            if !state.resumes.contains(&a[0]) {
                state.resumes.push(a[0]);
            }
            Ok(0)
        }
        "ForceExit" | "AlarmsActive" => Ok(0),
        "CheckPrivLevel" | "CanStartApplet" => Ok(1),
        "RegisterNotify" | "RegisterSystemCallback" | "SetAlarm" | "CancelAlarm" => {
            tracing::warn!("stub IShell::{name}({:#x}, {:#x}, {:#x})", a[0], a[1], a[2]);
            Ok(SUCCESS)
        }
        "MessageBoxText" | "MessageBox" => {
            tracing::debug!("IShell::{name}({:#x}, {:#x}, {:#x})", a[0], a[1], a[2]);
            let (title, body) = if name == "MessageBoxText" {
                (read_wide(core, a[0])?, read_wide(core, a[1])?)
            } else {
                let file = normalize(&read_string(core, a[0])?);
                let resources = brew.resources(&file).await;
                let string = |id: u32| resources.as_ref().and_then(|x| x.string(id as u16)).unwrap_or_default();
                (string(a[1]), string(a[2]))
            };
            controls::message_box(core, brew, &title, &body)?;
            brew.state.lock().message_box = true;
            Ok(1)
        }
        "Prompt" => {
            tracing::warn!("stub IShell::Prompt({:#x})", a[0]);
            Ok(0)
        }
        _ => {
            brew.stub(Interface::Shell as u32, method, &format!("IShell::{name}"), core);
            Ok(0)
        }
    }
}

/// A module cancelling a callback record it had scheduled.
pub async fn handle_cancel(core: &mut ArmCore, brew: &mut Brew, _id: SvcId) -> Result<()> {
    let (_, lr) = core.read_pc_lr()?;
    let callback = core.read_param(0)?;
    tracing::debug!("cancel callback {callback:#x}");
    let mut state = brew.state.lock();
    state.resumes.retain(|x| *x != callback);
    state.timers.retain(|x| !(x.function == callback && x.user == callback));
    drop(state);
    write_generic(core, callback + CALLBACK_CANCEL, [0u32, 0])?;
    0u32.write(core, lr)
}

async fn call_callback(core: &mut ArmCore, callback: u32) -> Result<()> {
    write_generic(core, callback + CALLBACK_CANCEL, [0u32, 0])?;
    let [function, user]: [u32; 2] = read_generic(core, callback + CALLBACK_NOTIFY)?;
    if function != 0 {
        let _: () = core.run_function(function, &[user]).await?;
    }
    Ok(())
}

async fn fire(core: &mut ArmCore, brew: &Brew, timer: Timer) -> Result<()> {
    match timer.function {
        TIMER_ANIMATE => {
            if let Some(delay) = image::animate(core, brew, timer.user)? {
                let due = brew.now() + delay;
                brew.state.lock().timers.push(Timer { due, ..timer });
            }
            Ok(())
        }
        TIMER_IMAGE_READY => image::notify(core, timer.user).await,
        TIMER_SOUND_DONE => sound::done(core, brew, timer.user).await,
        TIMER_CONNECT => network::connect_failed(core, brew, timer.user).await,
        function if function < TIMER_HOST => Ok(()),
        function if function == timer.user => call_callback(core, function).await,
        function => {
            tracing::debug!("timer {function:#x}({:#x})", timer.user);
            let _: () = core.run_function(function, &[timer.user]).await?;
            Ok(())
        }
    }
}

/// Starts the applet and feeds it events, timers and callbacks until it closes.
pub async fn run(core: &mut ArmCore, brew: &Brew) -> Result<()> {
    let (class_id, display) = {
        let state = brew.state.lock();
        (state.class_id, state.display)
    };
    let start = alloc(core, 24)?;
    write_generic(core, start, [0u32, class_id, display])?;
    let (width, height) = brew.screen_size();
    write_generic(core, start + 12, [0i16, 0, width as i16, height as i16])?;
    send_event(core, brew, EVENT_START, 0, start).await?;
    free(core, start)?;

    loop {
        if brew.state.lock().closing {
            send_event(core, brew, EVENT_STOP, 0, 0).await?;
            brew.system.platform().exit();
            return Ok(());
        }

        let mut events = Vec::new();
        while let Some(event) = brew.system.event_queue().pop() {
            events.push(event);
        }
        for event in events {
            match event {
                Event::Keydown(key) | Event::Keyrepeat(key) => {
                    if brew.state.lock().message_box {
                        // Keys go to the message box; select or clear closes it.
                        if matches!(key, KeyCode::OK | KeyCode::CLEAR | KeyCode::LEFT_SOFT_KEY | KeyCode::RIGHT_SOFT_KEY) {
                            brew.state.lock().message_box = false;
                            send_event(core, brew, EVENT_DIALOG_END, 0, 0).await?;
                        }
                    } else if let Some(code) = key_code(key) {
                        send_event(core, brew, EVENT_KEY_PRESS, code, 0).await?;
                        send_event(core, brew, EVENT_KEY, code, 0).await?;
                    }
                }
                Event::Keyup(key) => {
                    if let Some(code) = key_code(key) {
                        send_event(core, brew, EVENT_KEY_RELEASE, code, 0).await?;
                    }
                }
                Event::Redraw => display::present(core, brew)?,
                Event::Timer { callback, .. } => callback().await?,
                _ => {}
            }
        }

        let posted = core::mem::take(&mut brew.state.lock().posted);
        for [event, word, long] in posted {
            send_event(core, brew, event, word, long).await?;
        }

        let resumes = core::mem::take(&mut brew.state.lock().resumes);
        for callback in resumes {
            call_callback(core, callback).await?;
        }

        let now = brew.now();
        let mut due: Vec<Timer> = {
            let mut state = brew.state.lock();
            let due = state.timers.iter().filter(|x| x.due <= now).copied().collect();
            state.timers.retain(|x| x.due > now);
            due
        };
        due.sort_by_key(|x| x.due);
        for timer in due {
            fire(core, brew, timer).await?;
        }

        let rest = {
            let state = brew.state.lock();
            if !state.resumes.is_empty() || !state.posted.is_empty() {
                0
            } else {
                let now = brew.now();
                state.timers.iter().map(|x| x.due.saturating_sub(now)).min().unwrap_or(IDLE).min(IDLE)
            }
        };
        if rest == 0 {
            brew.system.yield_now().await;
        } else {
            brew.system.sleep(rest).await;
        }
    }
}

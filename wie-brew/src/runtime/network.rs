//! The network, as a handset without data service: every connection fails and says so through
//! the callbacks a module waits on.

use wie_core_arm::ArmCore;
use wie_util::{Result, read_generic, write_generic};

use super::{Brew, Interface, SUCCESS, TIMER_CONNECT, Timer, add_ref, free, generic, release};

/// "Network subsystem unavailable".
const NO_NETWORK: u32 = 0x22a;
const NET_ERROR: u32 = -1i32 as u32;
/// The data link's state: closed.
const LINK_CLOSED: u32 = 4;

/// Offset in a callback record of what the shell needs to resume it.
const SOCKET_CONNECT: u32 = 8;

fn later(brew: &Brew, function: u32, user: u32) {
    if function != 0 {
        let due = brew.now();
        brew.state.lock().timers.push(Timer { due, function, user });
    }
}

pub async fn call_manager(core: &mut ArmCore, brew: &mut Brew, method: u32) -> Result<u32> {
    let object = core.read_param(0)?;
    let (a, b, c) = (core.read_param(1)?, core.read_param(2)?, core.read_param(3)?);
    let name = Interface::NetMgr.methods().get(method as usize).copied().unwrap_or("?");
    if method >= 2 {
        tracing::debug!("INetMgr::{name}({a:#x}, {b:#x}, {c:#x})");
    }
    match method {
        0 => add_ref(core, object),
        1 => release(core, object),
        3 => {
            if a != 0 {
                write_generic(core, a, NO_NETWORK)?;
            }
            if c != 0 {
                let mut state = brew.state.lock();
                if !state.resumes.contains(&c) {
                    state.resumes.push(c);
                }
            }
            Ok(0)
        }
        4 => Ok(NO_NETWORK),
        5 => brew.new_object(core, Interface::Socket, 16),
        6 => Ok(LINK_CLOSED),
        2 | 7..=11 => Ok(0),
        _ => generic(core, brew, Interface::NetMgr, method),
    }
}

pub async fn call_socket(core: &mut ArmCore, brew: &mut Brew, method: u32) -> Result<u32> {
    let object = core.read_param(0)?;
    let (a, b, c) = (core.read_param(1)?, core.read_param(2)?, core.read_param(3)?);
    let name = Interface::Socket.methods().get(method as usize).copied().unwrap_or("?");
    if method >= 2 {
        tracing::debug!("ISocket::{name}({a:#x}, {b:#x}, {c:#x})");
    }
    match method {
        0 => add_ref(core, object),
        1 => {
            let left = release(core, object)?;
            if left == 0 {
                brew.state.lock().timers.retain(|x| !(x.function == TIMER_CONNECT && x.user == object));
                free(core, object)?;
            }
            Ok(left)
        }
        2 | 14 => {
            later(brew, a, b);
            Ok(0)
        }
        7 => {
            let user = core.read_param(4)?;
            write_generic(core, object + SOCKET_CONNECT, [c, user])?;
            let due = brew.now() + 100;
            brew.state.lock().timers.push(Timer {
                due,
                function: TIMER_CONNECT,
                user: object,
            });
            Ok(SUCCESS)
        }
        6 => Ok(NO_NETWORK),
        4 | 8 | 15 => Ok(0),
        3 | 5 | 9..=13 => Ok(NET_ERROR),
        _ => generic(core, brew, Interface::Socket, method),
    }
}

/// Tells the module its connection attempt failed.
pub async fn connect_failed(core: &mut ArmCore, brew: &Brew, socket: u32) -> Result<()> {
    if brew.interface_of(core, socket) != Some(Interface::Socket) {
        return Ok(());
    }
    let [function, user]: [u32; 2] = read_generic(core, socket + SOCKET_CONNECT)?;
    if function != 0 {
        tracing::debug!("connect failed {function:#x}({user:#x})");
        let _: () = core.run_function(function, &[user, NO_NETWORK]).await?;
    }
    Ok(())
}

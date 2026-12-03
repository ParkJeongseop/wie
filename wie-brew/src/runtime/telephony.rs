//! What a module can ask about the phone and its own licence.

use wie_backend::DEFAULT_PHONE_NUMBER;
use wie_core_arm::ArmCore;
use wie_util::{ByteWrite, Result, write_generic};

use super::{Brew, Interface, SUCCESS, add_ref, generic, memory::write_string, release};

/// Status flags: digital service, and registered with the network.
const PHONE_IDLE: u32 = 1;
const DIGITAL: u32 = 1 << 1;
const REGISTERED: u32 = 1 << 6;

pub async fn call_tapi(core: &mut ArmCore, brew: &mut Brew, method: u32) -> Result<u32> {
    let object = core.read_param(0)?;
    let a = core.read_param(1)?;
    match method {
        0 => add_ref(core, object),
        1 => release(core, object),
        3 => {
            tracing::debug!("ITAPI::GetStatus({a:#x})");
            // Sixteen bytes of number, then one word: the phone state in its low byte (idle) and
            // the flags above it.
            core.write_bytes(a, &[0; 16])?;
            write_string(core, a, DEFAULT_PHONE_NUMBER.as_bytes())?;
            write_generic(core, a + 16, PHONE_IDLE | (DIGITAL | REGISTERED) << 8)?;
            Ok(SUCCESS)
        }
        8 => Ok(0),
        _ => generic(core, brew, Interface::Tapi, method),
    }
}

pub async fn call_license(core: &mut ArmCore, brew: &mut Brew, method: u32) -> Result<u32> {
    let object = core.read_param(0)?;
    let a = core.read_param(1)?;
    match method {
        0 => add_ref(core, object),
        1 => release(core, object),
        2 => {
            tracing::debug!("ILicense::IsExpired()");
            Ok(0)
        }
        3 => {
            tracing::debug!("ILicense::GetInfo({a:#x})");
            if a != 0 {
                write_generic(core, a, 0u32)?;
            }
            Ok(0)
        }
        _ => generic(core, brew, Interface::License, method),
    }
}

/// The carrier's handset information object. Its one query fills a record with the handset's
/// model name (ten bytes) and the subscriber's number (from offset 10), and answers true.
/// Modules pick per-handset settings by the model, and some refuse one they do not list.
/// The model named is one with a 16-bit screen that the modules seen treat as an ordinary
/// handset: others are on their lists of models to handle specially.
pub const HANDSET_MODEL: &[u8] = b"V711\0\0\0\0\0\0";

pub async fn call_subscriber(core: &mut ArmCore, brew: &mut Brew, method: u32) -> Result<u32> {
    let object = core.read_param(0)?;
    let a = core.read_param(1)?;
    match method {
        0 => add_ref(core, object),
        1 => release(core, object),
        2 => {
            tracing::debug!("handset information({a:#x})");
            core.write_bytes(a, HANDSET_MODEL)?;
            write_string(core, a + 10, &DEFAULT_PHONE_NUMBER.as_bytes()[..10])?;
            // The answer is a boolean: modules give up on zero.
            Ok(1)
        }
        _ => generic(core, brew, Interface::Subscriber, method),
    }
}

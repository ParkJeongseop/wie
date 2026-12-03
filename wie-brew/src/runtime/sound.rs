//! Sound players and the tone and vibration interface.

use alloc::vec::Vec;

use wie_backend::AudioHandle;
use wie_core_arm::ArmCore;
use wie_util::{Result, read_generic, write_generic};

use super::{
    Brew, Interface, add_ref,
    file::{drain, normalize},
    free, generic,
    memory::{read, read_string},
    release,
};

const INPUT_FILE: u32 = 1;
const INPUT_BUFFER: u32 = 2;

#[derive(Default)]
pub struct SoundState {
    playing: Option<(u32, AudioHandle)>,
}

/// Player record: at +8 the kind of input, +12 its data, +16 its size, +20 and +24 the status
/// callback and its user value.
const INPUT: u32 = 8;
const DATA: u32 = 12;
const SIZE: u32 = 16;

fn stop(brew: &Brew, player: Option<u32>) {
    let mut state = brew.state.lock();
    if let Some((owner, handle)) = state.sound.playing
        && player.is_none_or(|x| x == owner)
    {
        brew.system.audio().stop(handle);
        state.sound.playing = None;
    }
}

async fn data(core: &mut ArmCore, brew: &Brew, player: u32) -> Result<Vec<u8>> {
    let input: u32 = read_generic(core, player + INPUT)?;
    let pointer: u32 = read_generic(core, player + DATA)?;
    let size: u32 = read_generic(core, player + SIZE)?;
    Ok(match input {
        INPUT_FILE if pointer != 0 => {
            let key = normalize(&read_string(core, pointer)?);
            brew.read_file(&key).await.unwrap_or_default()
        }
        INPUT_BUFFER if pointer != 0 => read(core, pointer, size)?,
        _ => Vec::new(),
    })
}

pub async fn call_player(core: &mut ArmCore, brew: &mut Brew, method: u32) -> Result<u32> {
    let player = core.read_param(0)?;
    let (a, b) = (core.read_param(1)?, core.read_param(2)?);
    match method {
        0 => add_ref(core, player),
        1 => {
            let left = release(core, player)?;
            if left == 0 {
                stop(brew, Some(player));
                free(core, player)?;
            }
            Ok(left)
        }
        2 => {
            tracing::debug!("ISoundPlayer::RegisterNotify({a:#x}, {b:#x})");
            write_generic(core, player + 20, [a, b])?;
            Ok(0)
        }
        3 => {
            tracing::debug!("ISoundPlayer::Set({a}, {b:#x})");
            write_generic(core, player + INPUT, [a & 0xff, b])?;
            Ok(0)
        }
        4 => {
            let data = data(core, brew, player).await?;
            tracing::debug!("ISoundPlayer::Play() {} bytes {:02x?}", data.len(), &data[..data.len().min(4)]);
            stop(brew, None);
            if data.starts_with(b"MMMD") {
                let mut audio = brew.system.audio();
                match audio.load_smaf(&data) {
                    Ok(handle) => {
                        let _ = audio.play(handle, false);
                        drop(audio);
                        brew.state.lock().sound.playing = Some((player, handle));
                    }
                    Err(error) => tracing::warn!("Unplayable sound: {error:?}"),
                }
            } else if !data.is_empty() {
                tracing::warn!("Unsupported sound format {:02x?}", &data[..data.len().min(4)]);
            }
            Ok(0)
        }
        5 => {
            tracing::debug!("ISoundPlayer::Stop()");
            stop(brew, Some(player));
            Ok(0)
        }
        12 => {
            tracing::debug!("ISoundPlayer::SetVolume({a})");
            Ok(0)
        }
        16 => {
            tracing::debug!("ISoundPlayer::SetStream({a:#x})");
            if let Some(data) = drain(core, brew, a).await? {
                let buffer = super::alloc(core, data.len() as u32)?;
                wie_util::ByteWrite::write_bytes(core, buffer, &data)?;
                write_generic(core, player + INPUT, [INPUT_BUFFER, buffer, data.len() as u32])?;
            }
            Ok(0)
        }
        17 => {
            let info: [u32; 3] = read_generic(core, a)?;
            tracing::debug!("ISoundPlayer::SetInfo({:?})", info);
            write_generic(core, player + INPUT, [info[0] & 0xff, info[1], info[2]])?;
            Ok(0)
        }
        _ => generic(core, brew, Interface::SoundPlayer, method),
    }
}

pub async fn call_sound(core: &mut ArmCore, brew: &mut Brew, method: u32) -> Result<u32> {
    let sound = core.read_param(0)?;
    let a = core.read_param(1)?;
    match method {
        0 => add_ref(core, sound),
        1 => release(core, sound),
        10 => {
            tracing::debug!("ISound::Vibrate({})", a & 0xffff);
            brew.system.platform().vibrate((a & 0xffff) as u64, 0xff);
            Ok(0)
        }
        11 => {
            tracing::debug!("ISound::StopVibrate()");
            Ok(0)
        }
        _ => generic(core, brew, Interface::Sound, method),
    }
}

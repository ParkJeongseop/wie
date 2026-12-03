//! Image viewers: a decoded picture, possibly a strip of animation frames, drawn onto the
//! display's destination.

use bytemuck::{Pod, Zeroable};

use wie_backend::canvas::decode_image;
use wie_core_arm::ArmCore;
use wie_util::{Result, read_generic, write_generic};

use super::{
    Brew, Interface, TIMER_ANIMATE, TIMER_IMAGE_READY, Timer, add_ref,
    bitmap::{self, Dib, MAGENTA, ROP_COPY, ROP_TRANSPARENT, Rect},
    display::Display,
    file::drain,
    free, generic, release,
};

const PARM_SIZE: u32 = 0;
const PARM_OFFSET: u32 = 1;
const PARM_CXFRAME: u32 = 2;
const PARM_ROP: u32 = 3;
const PARM_NFRAMES: u32 = 4;
const PARM_RATE: u32 = 5;
const PARM_GETROP: u32 = 9;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct ImageRecord {
    vtable: u32,
    references: u32,
    bitmap: u32,
    width: u16,
    height: u16,
    frame_width: u16,
    frames: u16,
    rop: u32,
    offset: [i16; 2],
    size: [i16; 2],
    rate: u32,
    /// Where an animation draws, the frame it is on and whether it runs.
    position: [i16; 2],
    frame: u16,
    running: u16,
    notify: [u32; 2],
}

/// Creates a viewer for encoded image data, or 0 if the data is not an image.
pub fn create(core: &mut ArmCore, brew: &Brew, data: &[u8]) -> Result<u32> {
    let image = brew.new_object(core, Interface::Image, size_of::<ImageRecord>() as u32)?;
    if !data.is_empty() && !load(core, brew, image, data)? {
        free(core, image)?;
        return Ok(0);
    }
    Ok(image)
}

fn load(core: &mut ArmCore, brew: &Brew, image: u32, data: &[u8]) -> Result<bool> {
    let Ok(decoded) = decode_image(data) else {
        tracing::warn!("Undecodable image, {} bytes starting {:02x?}", data.len(), &data[..data.len().min(8)]);
        // An animation in the handset's own format: keep its size so that layout still works,
        // and draw nothing.
        if data.starts_with(b"SAF\0") && data.len() > 16 {
            let mut record: ImageRecord = read_generic(core, image)?;
            record.width = data[14] as u16;
            record.height = data[15] as u16;
            record.frame_width = record.width;
            record.frames = 1;
            record.size = [record.width as i16, record.height as i16];
            write_generic(core, image, record)?;
            return Ok(true);
        }
        return Ok(false);
    };
    let bitmap = bitmap::from_image(core, brew, &*decoded)?;
    let mut record: ImageRecord = read_generic(core, image)?;
    record.rop = ROP_COPY;
    // Formats with their own transparency draw without the pixels they mark as clear.
    if !data.starts_with(b"BM") {
        let dib = Dib::read(core, bitmap)?;
        let mut rows = dib.rows(core, 0, dib.height as i32)?;
        let mut clear = false;
        for y in 0..dib.height as i32 {
            for x in 0..dib.width as i32 {
                if decoded.get_pixel(x, y).a < 128 {
                    rows.set(x, y, MAGENTA);
                    clear = true;
                } else if rows.get(x, y) == MAGENTA {
                    rows.set(x, y, MAGENTA ^ 0x20);
                }
            }
        }
        if clear {
            rows.store(core)?;
            record.rop = ROP_TRANSPARENT;
        }
    }
    if record.bitmap != 0 {
        bitmap::release(core, record.bitmap)?;
    }
    record.bitmap = bitmap;
    record.width = decoded.width() as u16;
    record.height = decoded.height() as u16;
    record.frame_width = record.width;
    record.frames = 1;
    record.size = [record.width as i16, record.height as i16];
    record.offset = [0, 0];
    write_generic(core, image, record)?;
    Ok(true)
}

fn draw(core: &mut ArmCore, brew: &Brew, record: &ImageRecord, frame: i32, x: i32, y: i32) -> Result<()> {
    if record.bitmap == 0 {
        return Ok(());
    }
    let display = Display::read(core, brew.state.lock().display)?;
    let animated = record.frames > 1;
    let width = if animated { record.frame_width as i32 } else { record.size[0] as i32 };
    let sx = record.offset[0] as i32 + if animated { frame.max(0) * record.frame_width as i32 } else { 0 };
    let area = Rect::new(x, y, width.min(record.size[0] as i32), record.size[1] as i32);
    bitmap::blit(
        core,
        display.destination,
        display.clip(),
        area.x,
        area.y,
        area.width,
        area.height,
        record.bitmap,
        sx,
        record.offset[1] as i32,
        record.rop,
    )
}

/// Advances a running animation by one frame. Returns when the next frame is due.
pub fn animate(core: &mut ArmCore, brew: &Brew, image: u32) -> Result<Option<u64>> {
    if brew.interface_of(core, image) != Some(Interface::Image) {
        return Ok(None);
    }
    let mut record: ImageRecord = read_generic(core, image)?;
    if record.running == 0 || record.frames <= 1 {
        return Ok(None);
    }
    record.frame = (record.frame + 1) % record.frames;
    write_generic(core, image, record)?;
    draw(
        core,
        brew,
        &record,
        record.frame as i32,
        record.position[0] as i32,
        record.position[1] as i32,
    )?;
    super::display::present(core, brew)?;
    Ok(Some(record.rate.max(20) as u64))
}

pub async fn call(core: &mut ArmCore, brew: &mut Brew, method: u32) -> Result<u32> {
    let image = core.read_param(0)?;
    let (a, b, c) = (core.read_param(1)?, core.read_param(2)?, core.read_param(3)?);
    let mut record: ImageRecord = read_generic(core, image)?;
    match method {
        0 => add_ref(core, image),
        1 => {
            let left = release(core, image)?;
            if left == 0 {
                tracing::debug!("IImage::Release({image:#x})");
                if record.bitmap != 0 {
                    bitmap::release(core, record.bitmap)?;
                }
                free(core, image)?;
            }
            Ok(left)
        }
        2 => {
            tracing::debug!("IImage::Draw({image:#x}, {}, {})", a as i32, b as i32);
            draw(core, brew, &record, 0, a as i32, b as i32)?;
            Ok(0)
        }
        3 => {
            tracing::debug!("IImage::DrawFrame({image:#x}, {}, {}, {})", a as i32, b as i32, c as i32);
            draw(core, brew, &record, a as i32, b as i32, c as i32)?;
            Ok(0)
        }
        4 => {
            tracing::debug!("IImage::GetInfo({image:#x}, {a:#x})");
            write_generic(
                core,
                a,
                [record.width, record.height, 256, (record.frames > 1) as u16, record.frame_width],
            )?;
            Ok(0)
        }
        5 => {
            tracing::debug!("IImage::SetParm({image:#x}, {a}, {}, {})", b as i32, c as i32);
            match a {
                PARM_SIZE => record.size = [b as i16, c as i16],
                PARM_OFFSET => record.offset = [b as i16, c as i16],
                PARM_CXFRAME => {
                    if b != 0 {
                        record.frame_width = b as u16;
                        record.frames = (record.width / record.frame_width.max(1)).max(1);
                    }
                }
                PARM_ROP => record.rop = b & 0xff,
                PARM_NFRAMES => {
                    if b != 0 {
                        record.frames = b as u16;
                        record.frame_width = (record.width / record.frames).max(1);
                    }
                }
                PARM_RATE => record.rate = b,
                PARM_GETROP => {
                    if b != 0 {
                        write_generic(core, b, record.rop)?;
                    }
                }
                _ => brew.stub(Interface::Image as u32, 0x80 + a, "IImage::SetParm", core),
            }
            write_generic(core, image, record)?;
            Ok(0)
        }
        6 => {
            tracing::debug!("IImage::Start({image:#x}, {}, {})", a as i32, b as i32);
            record.position = [a as i16, b as i16];
            record.frame = 0;
            let already = record.running != 0;
            record.running = 1;
            write_generic(core, image, record)?;
            draw(core, brew, &record, 0, a as i32, b as i32)?;
            if !already && record.frames > 1 {
                let due = brew.now() + record.rate.max(20) as u64;
                brew.state.lock().timers.push(Timer {
                    due,
                    function: 0,
                    user: image,
                });
            }
            Ok(0)
        }
        7 => {
            tracing::debug!("IImage::Stop({image:#x})");
            record.running = 0;
            write_generic(core, image, record)?;
            brew.state.lock().timers.retain(|x| !(x.function == TIMER_ANIMATE && x.user == image));
            Ok(0)
        }
        8 => {
            tracing::debug!("IImage::SetStream({image:#x}, {a:#x})");
            if let Some(data) = drain(core, brew, a).await? {
                load(core, brew, image, &data)?;
            }
            let record: ImageRecord = read_generic(core, image)?;
            if record.notify[0] != 0 {
                let due = brew.now();
                brew.state.lock().timers.push(Timer {
                    due,
                    function: TIMER_IMAGE_READY,
                    user: image,
                });
            }
            Ok(0)
        }
        9 => Ok(0),
        10 => {
            tracing::debug!("IImage::Notify({image:#x}, {a:#x}, {b:#x})");
            record.notify = [a, b];
            write_generic(core, image, record)?;
            if record.bitmap != 0 {
                let due = brew.now();
                brew.state.lock().timers.push(Timer {
                    due,
                    function: TIMER_IMAGE_READY,
                    user: image,
                });
            }
            Ok(0)
        }
        _ => generic(core, brew, Interface::Image, method),
    }
}

/// Tells the module an image finished decoding: its callback gets the user value, the image, a
/// description and an error code.
pub async fn notify(core: &mut ArmCore, image: u32) -> Result<()> {
    let record: ImageRecord = read_generic(core, image)?;
    if record.notify[0] == 0 {
        return Ok(());
    }
    let info = super::alloc(core, 12)?;
    write_generic(
        core,
        info,
        [record.width, record.height, 256, (record.frames > 1) as u16, record.frame_width],
    )?;
    let _: () = core.run_function(record.notify[0], &[record.notify[1], image, info, 0]).await?;
    free(core, info)
}

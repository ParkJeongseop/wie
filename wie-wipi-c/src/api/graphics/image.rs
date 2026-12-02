use alloc::{borrow::Cow, boxed::Box, vec, vec::Vec};

use bytemuck::{Pod, Zeroable, cast_slice};
use wie_backend::canvas::{ArgbPixel, Clip, Color, Image, PixelType, Rgb565Pixel, decode_image};
use wie_util::{Result, WieError, read_generic, write_generic};

use wipi_types::wipic::{WIPICFramebuffer, WIPICIndirectPtr, WIPICWord};

use crate::{api::graphics::framebuffer::FrameBuffer, context::WIPICContext};

/// `MC_GrpImage` as the specification and the handset's own macros lay it out: the image's pixels
/// and mask are framebuffer *handles* (`MC_GrpFrameBuffer`), not framebuffers inlined. A title that
/// reads an image through those macros follows word zero to a framebuffer record and switches on
/// its depth field (`(bpp << 24) >> 27`, 2 for 16-bit and 4 for 32-bit surfaces); with the
/// framebuffer inlined, word zero was the width and 폴라폴리2007 dereferenced 74.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct ImageRecord {
    pub img: WIPICIndirectPtr,
    pub mask: WIPICIndirectPtr,
    pub loop_count: WIPICWord,
    pub delay: WIPICWord,
    pub animated: WIPICWord,
    pub buf: WIPICIndirectPtr,
    pub offset: WIPICWord,
    pub current: WIPICWord,
    pub len: WIPICWord,
}

/// An encoded image as the handset keeps one: RGB565 pixels (little endian) and one alpha byte per
/// pixel, 255 opaque. A transparent pixel keeps its own colour, since the decode is not
/// premultiplied: titles that blit an image themselves key on that colour.
pub struct Rgb565Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub alpha: Vec<u8>,
}

impl Rgb565Image {
    pub fn decode(context: &mut dyn WIPICContext, buf: WIPICIndirectPtr, offset: WIPICWord, len: WIPICWord) -> Result<Self> {
        let address = context.data_ptr(buf)?.checked_add(offset).ok_or(WieError::AllocationFailure)?;
        let mut data = vec![0; len as usize];
        context.read_bytes(address, &mut data)?;
        let image = decode_image(&data)?;

        let (width, height) = (image.width(), image.height());
        let count = (width as usize).checked_mul(height as usize).ok_or(WieError::AllocationFailure)?;
        let mut pixels = Vec::with_capacity(count * 2);
        let mut alpha = Vec::with_capacity(count);
        for y in 0..height as i32 {
            for x in 0..width as i32 {
                let color = image.get_pixel(x, y);
                pixels.extend_from_slice(&Rgb565Pixel::from_color(color).to_le_bytes());
                alpha.push(color.a);
            }
        }

        Ok(Self {
            width,
            height,
            pixels,
            alpha,
        })
    }

    /// The part of an RGB565 image a draw reaches, read out of guest memory to be drawn: `pixels`
    /// is `stride` pixels a row, and `alpha`, one byte per pixel with the same stride, is its
    /// alpha (without it, 0xf81f is the transparent key). Titles draw small sprites out of large
    /// sheets, and the draw clips its source to the image bounds anyway, so only `region` (already
    /// within the image) is read.
    pub fn read_region(
        context: &mut dyn WIPICContext,
        pixels: WIPICWord,
        alpha: Option<WIPICWord>,
        stride: u32,
        region: Clip,
    ) -> Result<Box<dyn Image>> {
        let count = region.width as usize * region.height as usize;
        let mut rgb = vec![0u8; count * 2];
        read_rows(context, pixels, stride as usize * 2, region, 2, &mut rgb)?;
        let alpha = match alpha {
            Some(alpha) => {
                let mut bytes = vec![0u8; count];
                read_rows(context, alpha, stride as usize, region, 1, &mut bytes)?;
                bytes
            }
            None => rgb
                .chunks_exact(2)
                .map(|pixel| if u16::from_le_bytes([pixel[0], pixel[1]]) == 0xf81f { 0 } else { 0xff })
                .collect(),
        };

        Ok(Box::new(MaskedImage {
            width: region.width,
            height: region.height,
            pixels: rgb,
            alpha,
        }))
    }

    pub fn is_opaque(&self) -> bool {
        self.alpha.iter().all(|&a| a == 0xff)
    }
}

fn alloc_framebuffer(context: &mut dyn WIPICContext, width: u32, height: u32, bpp: u32, data: &[u8]) -> Result<WIPICIndirectPtr> {
    let buf = context.alloc(u32::try_from(data.len()).map_err(|_| WieError::AllocationFailure)?)?;
    context.write_bytes(context.data_ptr(buf)?, data)?;
    let record = context.alloc(size_of::<WIPICFramebuffer>() as WIPICWord)?;
    write_generic(
        context,
        context.data_ptr(record)?,
        WIPICFramebuffer {
            width,
            height,
            bpl: width * bpp / 8,
            bpp,
            buf,
        },
    )?;

    Ok(record)
}

/// Builds an `MC_GrpImage`: RGB565 pixels in `img`, the handset's own depth (a title that blits an
/// image itself writes it into the 16-bit screen with the depth it reads off `img`), and, when
/// the encoding has any transparency, its alpha in `mask`, one byte per pixel with 255 opaque —
/// what 폴라폴리2007's blitter blends with (`src + (dst - src) * (255 - mask) / 255`).
pub fn create_wipi_image(context: &mut dyn WIPICContext, buf: WIPICIndirectPtr, offset: WIPICWord, len: WIPICWord) -> Result<ImageRecord> {
    let image = Rgb565Image::decode(context, buf, offset, len)?;
    let img = alloc_framebuffer(context, image.width, image.height, 16, &image.pixels)?;
    let mask = if image.is_opaque() {
        WIPICIndirectPtr(0)
    } else {
        alloc_framebuffer(context, image.width, image.height, 8, &image.alpha)?
    };

    Ok(ImageRecord {
        img,
        mask,
        loop_count: 0,
        delay: 0,
        animated: 0,
        buf,
        offset,
        current: 0,
        len,
    })
}

pub fn decode_image_framebuffer(context: &mut dyn WIPICContext, buf: WIPICIndirectPtr, offset: WIPICWord, len: WIPICWord) -> Result<FrameBuffer> {
    let address = context.data_ptr(buf)?.checked_add(offset).ok_or(WieError::AllocationFailure)?;
    let mut data = vec![0; len as usize];
    context.read_bytes(address, &mut data)?;
    tracing::debug!(
        "decode_image_framebuffer(buf {:#x} -> {address:#x}, offset {offset:#x}, len {len:#x}): {:02x?}",
        buf.0,
        &data[..data.len().min(16)]
    );
    let image = decode_image(&data)?;
    FrameBuffer::from_image(context, &*image)
}

/// The image an `MC_GrpImage` holds, with its mask's alpha when it has one, for the platform's own
/// draws. An image without a mask leaves its magenta (RGB565 `0xf81f`) out: KTF titles cut sprites out of a
/// magenta backdrop that nothing in the file declares — 컴투스포춘골프3D's 8-bit BMPs, 럭키당구's
/// palette PNG glyphs without a `tRNS`, the bitmaps 헬싱 builds from its own format — and draw them
/// through `MC_grpDrawImage`. The key is applied here rather than as a mask on the record: titles
/// that blit for themselves read the mask handle (폴라폴리2007), and one more mask changes their path.
pub fn image_with_mask(context: &mut dyn WIPICContext, record: &ImageRecord, source: Clip) -> Result<(Box<dyn Image>, i32, i32)> {
    let img = FrameBuffer(read_generic(context, context.data_ptr(record.img)?)?);
    if img.0.bpp != 16 {
        return Ok((img.image(context)?, 0, 0));
    }

    let region = source.intersect(&Clip {
        x: 0,
        y: 0,
        width: img.0.width,
        height: img.0.height,
    });
    let alpha = if record.mask.0 == 0 {
        None
    } else {
        let mask: WIPICFramebuffer = read_generic(context, context.data_ptr(record.mask)?)?;
        Some(context.data_ptr(mask.buf)?)
    };
    let pixels = context.data_ptr(img.0.buf)?;
    let image = Rgb565Image::read_region(context, pixels, alpha, img.0.width, region)?;

    Ok((image, region.x, region.y))
}

/// Copies the rows of `region` (in pixels) out of a buffer of `row_bytes` per row into `out`
fn read_rows(context: &mut dyn WIPICContext, base: WIPICWord, row_bytes: usize, region: Clip, pixel_bytes: usize, out: &mut [u8]) -> Result<()> {
    let width = region.width as usize * pixel_bytes;
    if width == 0 {
        return Ok(());
    }
    if width == row_bytes {
        return context.read_bytes(base + (region.y as usize * row_bytes) as WIPICWord, out).map(|_| ());
    }
    for (row, chunk) in out.chunks_exact_mut(width).enumerate() {
        let offset = (region.y as usize + row) * row_bytes + region.x as usize * pixel_bytes;
        context.read_bytes(base + offset as WIPICWord, chunk)?;
    }

    Ok(())
}

/// RGB565 pixels (little endian) and their alpha bytes, drawn without converting the whole image
/// first: an image draw reads each pixel once, and building a 32-bit copy of every drawn region
/// was most of a frame for titles that draw many sprites.
struct MaskedImage {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    alpha: Vec<u8>,
}

// `Rgb565Pixel::to_color`'s expansion of 5- and 6-bit channels, by table: an image draw converts
// every pixel it reaches
const fn expand<const N: usize>(max: u32) -> [u8; N] {
    let mut table = [0; N];
    let mut i = 0;
    while i < N {
        table[i] = ((i as u32 * 255 + max / 2) / max) as u8;
        i += 1;
    }
    table
}
const FIVE_BITS: [u8; 32] = expand::<32>(31);
const SIX_BITS: [u8; 64] = expand::<64>(63);

impl MaskedImage {
    fn color(&self, index: usize) -> Color {
        let raw = u16::from_le_bytes([self.pixels[index * 2], self.pixels[index * 2 + 1]]) as usize;

        Color {
            a: self.alpha[index],
            r: FIVE_BITS[raw >> 11],
            g: SIX_BITS[(raw >> 5) & 0x3f],
            b: FIVE_BITS[raw & 0x1f],
        }
    }
}

impl Image for MaskedImage {
    fn width(&self) -> u32 {
        self.width
    }

    fn height(&self) -> u32 {
        self.height
    }

    fn bytes_per_pixel(&self) -> u32 {
        4
    }

    fn get_pixel(&self, x: i32, y: i32) -> Color {
        self.color((y as u32 * self.width + x as u32) as usize)
    }

    fn get_pixels(&self, x: i32, y: i32, colors: &mut [Color]) {
        let offset = (y as u32 * self.width + x as u32) as usize;
        let pixels = self.pixels[offset * 2..].chunks_exact(2);
        for ((color, pixel), &a) in colors.iter_mut().zip(pixels).zip(&self.alpha[offset..]) {
            let raw = u16::from_le_bytes([pixel[0], pixel[1]]) as usize;
            *color = Color {
                a,
                r: FIVE_BITS[raw >> 11],
                g: SIX_BITS[(raw >> 5) & 0x3f],
                b: FIVE_BITS[raw & 0x1f],
            };
        }
    }

    fn raw(&self) -> Cow<'_, [u8]> {
        let argb: Vec<u32> = (0..self.alpha.len()).map(|index| ArgbPixel::from_color(self.color(index))).collect();

        Cow::Owned(cast_slice(&argb).to_vec())
    }

    fn colors(&self) -> Vec<Color> {
        (0..self.alpha.len()).map(|index| self.color(index)).collect()
    }
}

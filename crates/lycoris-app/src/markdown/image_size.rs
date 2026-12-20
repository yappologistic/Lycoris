//! The size an image takes once decoded, read from its header without decoding it, so a
//! huge image is refused before GPUI spends memory on it.
//!
//! GPUI decodes every frame of an image to 4 bytes per pixel and keeps them all (an animated
//! GIF's too), so the decoded size is width × height × 4 × frames. The readers here look at
//! the header fields only: PNG's `IHDR`, GIF's logical screen and image descriptors, the
//! JPEG start-of-frame marker, WebP's `VP8 `/`VP8L`/`VP8X` chunks plus its `ANMF` frames,
//! an icon's directory (and the `IHDR` of each PNG in it), and a bitmap's info header.

use gpui::ImageFormat;

/// What an image needs once decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ImageSize {
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// How many frames GPUI keeps: 1 for a still image.
    pub(crate) frames: u32,
}

impl ImageSize {
    /// The bytes GPUI holds for the decoded image (4 per pixel per frame).
    pub(crate) fn decoded_bytes(self) -> u64 {
        u64::from(self.width) * u64::from(self.height) * 4 * u64::from(self.frames.max(1))
    }
}

/// The size of the `format` image in `bytes`, or `None` when its header is malformed.
pub(crate) fn image_size(format: ImageFormat, bytes: &[u8]) -> Option<ImageSize> {
    match format {
        ImageFormat::Png => png(bytes),
        ImageFormat::Gif => gif(bytes),
        ImageFormat::Jpeg => jpeg(bytes),
        ImageFormat::Webp => webp(bytes),
        ImageFormat::Ico => ico(bytes),
        ImageFormat::Bmp => bmp(bytes),
        _ => None,
    }
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn be16(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_be_bytes(
        bytes.get(at..at + 2)?.try_into().ok()?,
    )))
}

fn le16(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_le_bytes(
        bytes.get(at..at + 2)?.try_into().ok()?,
    )))
}

fn le24(bytes: &[u8], at: usize) -> Option<u32> {
    let [low, middle, high] = *bytes.get(at..at + 3)? else {
        return None;
    };
    Some(u32::from(low) | u32::from(middle) << 8 | u32::from(high) << 16)
}

fn le32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// The signature, then the `IHDR` chunk: width and height at offsets 16 and 20.
fn png(bytes: &[u8]) -> Option<ImageSize> {
    (bytes.get(12..16)? == b"IHDR").then_some(())?;
    Some(ImageSize {
        width: be32(bytes, 16)?,
        height: be32(bytes, 20)?,
        frames: 1,
    })
}

/// The largest image of an icon (`.ico`), each measured by its own header, never by the
/// directory: a PNG by its `IHDR`, a bitmap by its info header, whose height counts the
/// image and its mask (twice the image's). The directory's one-byte sizes (0 meaning 256)
/// only say which image is which: the decoder draws what the image's header says and
/// compares the two no further than 256, so a bitmap listed as 256 × 256 may decode to
/// 65535 × 65535. The decoder draws one image, so the largest is what counts; an icon with
/// no image, or with an image outside the file or without a header, has no size.
fn ico(bytes: &[u8]) -> Option<ImageSize> {
    let kind = le16(bytes, 2)?;
    let count = le16(bytes, 4)?;
    if le16(bytes, 0)? != 0 || kind != 1 || count == 0 {
        return None;
    }
    let mut largest: Option<ImageSize> = None;
    for index in 0..count {
        let entry = 6 + 16 * usize::try_from(index).ok()?;
        let length = usize::try_from(le32(bytes, entry + 8)?).ok()?;
        let offset = usize::try_from(le32(bytes, entry + 12)?).ok()?;
        let image = bytes.get(offset..offset.checked_add(length)?)?;
        let size = if image.starts_with(b"\x89PNG\r\n\x1a\n") {
            png(image)?
        } else {
            let (width, height) = bitmap_header(image, 0)?;
            ImageSize {
                width,
                height: height / 2,
                frames: 1,
            }
        };
        if largest.is_none_or(|known| size.decoded_bytes() > known.decoded_bytes()) {
            largest = Some(size);
        }
    }
    largest
}

/// A bitmap (`.bmp`): the info header after the 14-byte file header gives the width and
/// height.
fn bmp(bytes: &[u8]) -> Option<ImageSize> {
    (bytes.get(..2)? == b"BM").then_some(())?;
    let (width, height) = bitmap_header(bytes, 14)?;
    Some(ImageSize {
        width,
        height,
        frames: 1,
    })
}

/// The width and height a bitmap info header at `at` gives: 16-bit in the old 12-byte
/// header, 32-bit signed in every later one (a negative height is a top-down bitmap).
fn bitmap_header(bytes: &[u8], at: usize) -> Option<(u32, u32)> {
    if le32(bytes, at)? == 12 {
        return Some((le16(bytes, at + 4)?, le16(bytes, at + 6)?));
    }
    let signed = |at| i32::from_le_bytes(le32(bytes, at)?.to_le_bytes()).checked_abs();
    let width = u32::try_from(signed(at + 4)?).ok()?;
    let height = u32::try_from(signed(at + 8)?).ok()?;
    Some((width, height))
}

/// The logical screen size, then one frame per image descriptor (`0x2C`), skipping the
/// colour tables, extensions and image data sub-blocks in between. A frame reaching outside
/// the screen has no size: GPUI would allocate it at its own size, up to 65535 × 65535.
fn gif(bytes: &[u8]) -> Option<ImageSize> {
    let width = le16(bytes, 6)?;
    let height = le16(bytes, 8)?;
    let flags = *bytes.get(10)?;
    let mut at = 13;
    if flags & 0x80 != 0 {
        at += 3 << ((flags & 0x07) + 1);
    }
    let skip_sub_blocks = |mut at: usize| -> Option<usize> {
        loop {
            let length = usize::from(*bytes.get(at)?);
            at += 1;
            if length == 0 {
                return Some(at);
            }
            at += length;
        }
    };
    let mut frames = 0u32;
    loop {
        match *bytes.get(at)? {
            0x2C => {
                frames = frames.saturating_add(1);
                // GPUI's decoder allocates each frame at its own size, whatever the screen
                // says: a frame that does not fit inside the screen refuses the image
                // (browsers clip such frames, so only broken GIFs are lost).
                let (left, top) = (le16(bytes, at + 1)?, le16(bytes, at + 3)?);
                let (frame_width, frame_height) = (le16(bytes, at + 5)?, le16(bytes, at + 7)?);
                if left + frame_width > width || top + frame_height > height {
                    return None;
                }
                let local = *bytes.get(at + 9)?;
                at += 10;
                if local & 0x80 != 0 {
                    at += 3 << ((local & 0x07) + 1);
                }
                // LZW minimum code size, then the data sub-blocks.
                at = skip_sub_blocks(at + 1)?;
            }
            0x21 => at = skip_sub_blocks(at + 2)?,
            0x3B => break,
            _ => return None,
        }
    }
    Some(ImageSize {
        width,
        height,
        frames: frames.max(1),
    })
}

/// The first start-of-frame marker (`FFC0`–`FFCF` except `C4`, `C8`, `CC`): height, then
/// width.
fn jpeg(bytes: &[u8]) -> Option<ImageSize> {
    let mut at = 2;
    loop {
        if *bytes.get(at)? != 0xFF {
            return None;
        }
        let marker = *bytes.get(at + 1)?;
        match marker {
            // Fill bytes before a marker.
            0xFF => at += 1,
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                return Some(ImageSize {
                    height: be16(bytes, at + 5)?,
                    width: be16(bytes, at + 7)?,
                    frames: 1,
                });
            }
            // Markers without a length.
            0x01 | 0xD0..=0xD8 => at += 2,
            _ => at += 2 + usize::try_from(be16(bytes, at + 2)?).ok()?,
        }
    }
}

/// The RIFF chunks after `WEBP`, read the way `image-webp` 0.2.5 (GPUI's decoder) reads
/// them: only the first chunk says what the image is. A simple lossy (`VP8 `) or lossless
/// (`VP8L`) image has the size of its bitstream header. An extended one (`VP8X`) has the
/// canvas of that first chunk, whatever later `VP8X` chunks say (the decoder never reads
/// them), and one frame per `ANMF` chunk, each inside the canvas.
///
/// The decoder allocates a lossy bitstream at the size its own header declares and
/// compares it with the canvas or frame only afterwards (a 1 × 1 canvas can carry a
/// 16383 × 16383 frame: 400 MB of planes). So every bitstream must declare exactly the
/// size it is drawn at: one beside a `VP8X` the canvas, one inside an `ANMF` (after an
/// optional `ALPH`) the frame. An extended image with no bitstream at all has no size.
fn webp(bytes: &[u8]) -> Option<ImageSize> {
    const FIRST: usize = 12;
    let size = |(width, height)| ImageSize {
        width,
        height,
        frames: 1,
    };
    match bytes.get(FIRST..FIRST + 4)? {
        b"VP8 " | b"VP8L" => return bitstream(bytes, FIRST).map(size),
        b"VP8X" => {}
        _ => return None,
    }
    let canvas = (le24(bytes, FIRST + 12)? + 1, le24(bytes, FIRST + 15)? + 1);
    let mut at = next_chunk(bytes, FIRST)?;
    let mut frames = 0u32;
    let mut stills = 0u32;
    while let Some(fourcc) = bytes.get(at..at + 4) {
        let data = at + 8;
        match fourcc {
            b"ANMF" => {
                // A frame's offset (in units of two pixels) and size must fit the canvas.
                let x = le24(bytes, data)? * 2;
                let y = le24(bytes, data + 3)? * 2;
                let frame = (le24(bytes, data + 6)? + 1, le24(bytes, data + 9)? + 1);
                if x + frame.0 > canvas.0 || y + frame.1 > canvas.1 {
                    return None;
                }
                let mut inner = data + 16;
                if bytes.get(inner..inner + 4)? == b"ALPH" {
                    inner = next_chunk(bytes, inner)?;
                }
                if bitstream(bytes, inner)? != frame {
                    return None;
                }
                frames = frames.saturating_add(1);
            }
            b"VP8 " | b"VP8L" => {
                if bitstream(bytes, at)? != canvas {
                    return None;
                }
                stills = stills.saturating_add(1);
            }
            _ => {}
        }
        at = next_chunk(bytes, at)?;
    }
    if frames == 0 && stills == 0 {
        return None;
    }
    Some(ImageSize {
        width: canvas.0,
        height: canvas.1,
        frames: frames.max(1),
    })
}

/// The size the bitstream header of the `VP8 ` or `VP8L` chunk at `at` declares; `None`
/// for any other chunk.
fn bitstream(bytes: &[u8], at: usize) -> Option<(u32, u32)> {
    let data = at + 8;
    match bytes.get(at..at + 4)? {
        b"VP8 " => Some((
            le16(bytes, data + 6)? & 0x3FFF,
            le16(bytes, data + 8)? & 0x3FFF,
        )),
        b"VP8L" => {
            let bits = le32(bytes, data + 1)?;
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        _ => None,
    }
}

/// Where the chunk after the one at `at` starts: chunks are padded to an even length.
fn next_chunk(bytes: &[u8], at: usize) -> Option<usize> {
    let length = usize::try_from(le32(bytes, at + 4)?).ok()?;
    (at + 8).checked_add(length)?.checked_add(length % 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_bytes(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbaImage::new(width, height)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    /// An icon directory of `images` (each its directory width and height bytes, and the
    /// image data), as `.ico` files lay them out.
    fn ico_bytes(images: &[(u8, u8, Vec<u8>)]) -> Vec<u8> {
        let count = u16::try_from(images.len()).unwrap();
        let mut bytes = vec![0, 0, 1, 0];
        bytes.extend(count.to_le_bytes());
        let mut offset = 6 + 16 * images.len();
        for (width, height, data) in images {
            bytes.extend([*width, *height, 0, 0, 1, 0, 32, 0]);
            bytes.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
            bytes.extend(u32::try_from(offset).unwrap().to_le_bytes());
            offset += data.len();
        }
        for (_, _, data) in images {
            bytes.extend(data);
        }
        bytes
    }

    /// The info header of a `width` × `height` bitmap as an icon stores it: 40 bytes, 32
    /// bits a pixel, its height counting the image and its mask.
    fn icon_bitmap(width: i32, height: i32) -> Vec<u8> {
        let mut header = 40_u32.to_le_bytes().to_vec();
        header.extend(width.to_le_bytes());
        header.extend((2 * height).to_le_bytes());
        header.extend([1, 0, 32, 0]);
        header.resize(40, 0);
        header
    }

    #[test]
    fn an_icon_counts_its_largest_image() {
        let icon = ico_bytes(&[(16, 16, icon_bitmap(16, 16)), (32, 32, icon_bitmap(32, 32))]);
        assert_eq!(
            image_size(ImageFormat::Ico, &icon),
            Some(ImageSize {
                width: 32,
                height: 32,
                frames: 1
            })
        );
        // 0 in the directory means 256; a PNG inside is measured by its own header.
        let icon = ico_bytes(&[(0, 0, icon_bitmap(256, 256)), (0, 0, png_bytes(300, 280))]);
        assert_eq!(
            image_size(ImageFormat::Ico, &icon),
            Some(ImageSize {
                width: 300,
                height: 280,
                frames: 1
            })
        );
        let mut cut = ico_bytes(&[(16, 16, icon_bitmap(16, 16))]);
        cut.truncate(30);
        assert_eq!(
            image_size(ImageFormat::Ico, &cut),
            None,
            "data outside the file"
        );
        assert_eq!(
            image_size(ImageFormat::Ico, &ico_bytes(&[(16, 16, vec![0; 8])])),
            None,
            "a bitmap without its header"
        );
        assert_eq!(
            image_size(ImageFormat::Ico, &[0, 0, 1, 0, 0, 0]),
            None,
            "no image"
        );
        assert_eq!(
            image_size(ImageFormat::Ico, &[0, 0, 2, 0, 1, 0]),
            None,
            "a cursor"
        );
    }

    /// A bitmap in an icon is as large as its own header says, whatever the directory lists:
    /// the decoder compares the two only up to 256, so an image listed as 256 × 256 (or as
    /// 16 × 16 beside it) and 12,000 pixels a side in its header would decode to 576 MB.
    /// Measured by the directory, it passed every limit as 262 KB.
    #[test]
    fn an_icon_bitmap_is_measured_by_its_own_header_not_the_directory() {
        let huge = ImageSize {
            width: 12_000,
            height: 12_000,
            frames: 1,
        };
        let icon = ico_bytes(&[(0, 0, icon_bitmap(12_000, 12_000))]);
        assert_eq!(image_size(ImageFormat::Ico, &icon), Some(huge));
        let icon = ico_bytes(&[
            (16, 16, icon_bitmap(16, 16)),
            (0, 0, icon_bitmap(12_000, 12_000)),
        ]);
        assert_eq!(image_size(ImageFormat::Ico, &icon), Some(huge));
        // A top-down bitmap (a negative height) and the old 12-byte header are read too.
        let icon = ico_bytes(&[(48, 48, icon_bitmap(48, -48))]);
        assert_eq!(
            image_size(ImageFormat::Ico, &icon),
            Some(ImageSize {
                width: 48,
                height: 48,
                frames: 1
            })
        );
        let mut core = 12_u32.to_le_bytes().to_vec();
        core.extend(64_u16.to_le_bytes());
        core.extend(128_u16.to_le_bytes());
        assert_eq!(
            image_size(ImageFormat::Ico, &ico_bytes(&[(64, 64, core)])),
            Some(ImageSize {
                width: 64,
                height: 64,
                frames: 1
            })
        );
    }

    #[test]
    fn a_bitmap_reads_its_info_header() {
        let header = |info: &[u8]| {
            let mut bytes = b"BM".to_vec();
            bytes.extend([0; 12]);
            bytes.extend(info);
            bytes
        };
        let mut info = 40_u32.to_le_bytes().to_vec();
        info.extend(640_i32.to_le_bytes());
        info.extend((-480_i32).to_le_bytes());
        assert_eq!(
            image_size(ImageFormat::Bmp, &header(&info)),
            Some(ImageSize {
                width: 640,
                height: 480,
                frames: 1
            }),
            "a top-down bitmap"
        );
        let mut core = 12_u32.to_le_bytes().to_vec();
        core.extend(64_u16.to_le_bytes());
        core.extend(48_u16.to_le_bytes());
        assert_eq!(
            image_size(ImageFormat::Bmp, &header(&core)),
            Some(ImageSize {
                width: 64,
                height: 48,
                frames: 1
            })
        );
        let mut smallest = 40_u32.to_le_bytes().to_vec();
        smallest.extend(i32::MIN.to_le_bytes());
        smallest.extend(1_i32.to_le_bytes());
        assert_eq!(image_size(ImageFormat::Bmp, &header(&smallest)), None);
        assert_eq!(image_size(ImageFormat::Bmp, b"BM"), None);
    }

    /// A GIF of `width` × `height` with `frames` one-pixel frames, a global colour table and
    /// a graphic control extension before each frame.
    fn gif_bytes(width: u16, height: u16, frames: usize) -> Vec<u8> {
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend(width.to_le_bytes());
        bytes.extend(height.to_le_bytes());
        bytes.extend([0x80, 0, 0]); // a global table of 2 colours
        bytes.extend([0, 0, 0, 255, 255, 255]);
        for _ in 0..frames {
            bytes.extend([0x21, 0xF9, 4, 0, 10, 0, 0, 0]);
            bytes.extend([0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0]);
            bytes.extend([2, 2, 0x4C, 0x01, 0]);
        }
        bytes.push(0x3B);
        bytes
    }

    fn jpeg_bytes(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8];
        bytes.extend([0xFF, 0xE0, 0, 4, b'J', b'F']); // an APP0 segment to skip
        bytes.extend([0xFF, 0xC2, 0, 11, 8]);
        bytes.extend(height.to_be_bytes());
        bytes.extend(width.to_be_bytes());
        bytes.extend([1, 1, 0x11, 0]);
        bytes
    }

    fn riff(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut body = b"WEBP".to_vec();
        for (fourcc, data) in chunks {
            body.extend(*fourcc);
            body.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
            body.extend(data);
            if data.len() % 2 == 1 {
                body.push(0);
            }
        }
        let mut bytes = b"RIFF".to_vec();
        bytes.extend(u32::try_from(body.len()).unwrap().to_le_bytes());
        bytes.extend(body);
        bytes
    }

    /// A chunk as it sits in a RIFF body: code, length, data, padding.
    fn chunk(fourcc: [u8; 4], data: &[u8]) -> Vec<u8> {
        let mut bytes = fourcc.to_vec();
        bytes.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
        bytes.extend(data);
        if data.len() % 2 == 1 {
            bytes.push(0);
        }
        bytes
    }

    /// The data of a `VP8L` chunk whose header declares `width` × `height`.
    fn lossless(width: u32, height: u32) -> Vec<u8> {
        let mut data = vec![0x2F];
        data.extend(((width - 1) | ((height - 1) << 14)).to_le_bytes());
        data
    }

    /// The data of a `VP8 ` chunk whose header declares `width` × `height`.
    fn lossy(width: u16, height: u16) -> Vec<u8> {
        let mut data = vec![0, 0, 0, 0x9D, 0x01, 0x2A];
        data.extend(width.to_le_bytes());
        data.extend(height.to_le_bytes());
        data
    }

    /// The data of a `VP8X` chunk with a `width` × `height` canvas (animation flag set).
    fn extended(width: u32, height: u32) -> Vec<u8> {
        let mut data = vec![0x02, 0, 0, 0];
        data.extend(&(width - 1).to_le_bytes()[..3]);
        data.extend(&(height - 1).to_le_bytes()[..3]);
        data
    }

    /// The data of an `ANMF` chunk: a `width` × `height` frame at (`x`, `y`) holding the
    /// subchunks `inner`.
    fn anmf_data(x: u32, y: u32, width: u32, height: u32, inner: &[u8]) -> Vec<u8> {
        let mut data = Vec::new();
        for value in [x / 2, y / 2, width - 1, height - 1] {
            data.extend(&value.to_le_bytes()[..3]);
        }
        data.extend([0; 4]);
        data.extend(inner);
        data
    }

    #[test]
    fn still_images_report_their_pixels() {
        let size = |format, bytes: Vec<u8>| image_size(format, &bytes);
        assert_eq!(
            size(ImageFormat::Png, png_bytes(300, 20)),
            Some(ImageSize {
                width: 300,
                height: 20,
                frames: 1
            })
        );
        assert_eq!(
            size(ImageFormat::Jpeg, jpeg_bytes(1920, 1080)),
            Some(ImageSize {
                width: 1920,
                height: 1080,
                frames: 1
            })
        );
        // Lossy: a frame tag, the start code, then 14-bit sizes.
        let lossy = vec![0, 0, 0, 0x9D, 0x01, 0x2A, 0x80, 0x07, 0x38, 0x04];
        assert_eq!(
            size(ImageFormat::Webp, riff(&[(b"VP8 ", lossy)])),
            Some(ImageSize {
                width: 1920,
                height: 1080,
                frames: 1
            })
        );
        // Lossless: a signature byte, then width − 1 and height − 1 in 14 bits each.
        let bits: u32 = 0x63 | (0x31 << 14); // 99 and 49
        let mut lossless = vec![0x2F];
        lossless.extend(bits.to_le_bytes());
        assert_eq!(
            size(ImageFormat::Webp, riff(&[(b"VP8L", lossless)])),
            Some(ImageSize {
                width: 100,
                height: 50,
                frames: 1
            })
        );
    }

    #[test]
    fn animations_count_every_frame() {
        assert_eq!(
            image_size(ImageFormat::Gif, &gif_bytes(500, 400, 7)),
            Some(ImageSize {
                width: 500,
                height: 400,
                frames: 7
            })
        );
        let mut canvas = vec![0x02, 0, 0, 0];
        canvas.extend([0xFF, 0x03, 0]); // width − 1 = 1023
        canvas.extend([0xFF, 0x01, 0]); // height − 1 = 511
        let animated = riff(&[
            (b"VP8X", canvas),
            (b"ANIM", vec![0; 6]),
            (
                b"ANMF",
                anmf_data(0, 0, 1, 1, &chunk(*b"VP8L", &lossless(1, 1))),
            ),
            (
                b"ANMF",
                anmf_data(0, 0, 1, 1, &chunk(*b"VP8L", &lossless(1, 1))),
            ),
            (
                b"ANMF",
                anmf_data(0, 0, 1, 1, &chunk(*b"VP8L", &lossless(1, 1))),
            ),
        ]);
        let size = image_size(ImageFormat::Webp, &animated).unwrap();
        assert_eq!(
            size,
            ImageSize {
                width: 1024,
                height: 512,
                frames: 3
            }
        );
        assert_eq!(size.decoded_bytes(), 1024 * 512 * 4 * 3);
    }

    /// GPUI's GIF decoder allocates every frame at the frame's own size
    /// with no limit, so a 35-byte GIF with a 1 × 1 screen and a 65535 × 65535 frame asked
    /// for 17 GB. Every descriptor is checked against the screen, not only the screen.
    #[test]
    fn frames_outside_the_screen_have_no_size() {
        let frame = |left: u16, top: u16, width: u16, height: u16| {
            let mut bytes = b"GIF89a".to_vec();
            bytes.extend(100u16.to_le_bytes());
            bytes.extend(50u16.to_le_bytes());
            bytes.extend([0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
            // A first frame that fits, so the check reaches the second.
            bytes.extend([0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x4C, 0x01, 0]);
            bytes.push(0x2C);
            for value in [left, top, width, height] {
                bytes.extend(value.to_le_bytes());
            }
            bytes.extend([0, 2, 2, 0x4C, 0x01, 0, 0x3B]);
            image_size(ImageFormat::Gif, &bytes)
        };
        assert_eq!(
            frame(0, 0, 65_535, 65_535),
            None,
            "the largest frame a GIF can declare"
        );
        assert_eq!(frame(0, 0, 101, 50), None, "one pixel too wide");
        assert_eq!(frame(99, 0, 2, 1), None, "placed past the right edge");
        assert_eq!(frame(0, 49, 1, 2), None, "placed past the bottom edge");
        assert_eq!(
            frame(90, 40, 10, 10),
            Some(ImageSize {
                width: 100,
                height: 50,
                frames: 2
            }),
            "a frame in the corner fits"
        );
        // The same for an animated WebP's frames against its canvas.
        let mut canvas = vec![0x02, 0, 0, 0];
        canvas.extend([99, 0, 0, 49, 0, 0]); // 100 × 50
        let anmf =
            |x: u32, width: u32| anmf_data(x, 0, width, 1, &chunk(*b"VP8L", &lossless(width, 1)));
        let webp = |frame: Vec<u8>| {
            image_size(
                ImageFormat::Webp,
                &riff(&[(b"VP8X", canvas.clone()), (b"ANMF", frame)]),
            )
        };
        assert_eq!(webp(anmf(0, 16_000)), None);
        assert_eq!(webp(anmf(90, 12)), None);
        assert!(webp(anmf(90, 10)).is_some());
    }

    /// The decoder reads the canvas from the first chunk only, and
    /// allocates a lossy bitstream at the size its own header declares before comparing it
    /// with the canvas or frame.
    #[test]
    fn webp_is_read_from_its_first_chunk_and_every_bitstream_declares_its_drawn_size() {
        let webp = |chunks: &[(&[u8; 4], Vec<u8>)]| image_size(ImageFormat::Webp, &riff(chunks));
        let big = 4000;
        let full = anmf_data(0, 0, big, big, &chunk(*b"VP8L", &lossless(big, big)));
        let sized = |width, height, frames| {
            Some(ImageSize {
                width,
                height,
                frames,
            })
        };
        // A later `VP8X` is never read: the canvas stays the first one's.
        assert_eq!(
            webp(&[
                (b"VP8X", extended(big, big)),
                (b"ANMF", full),
                (b"VP8X", extended(1, 1)),
            ]),
            sized(big, big, 1)
        );
        // Only the first chunk says what the image is.
        assert_eq!(
            webp(&[(b"ANIM", vec![0; 6]), (b"VP8L", lossless(1, 1))]),
            None
        );
        assert_eq!(webp(&[(b"VP8X", extended(10, 10))]), None, "no bitstream");
        // A still extended image: its bitstream must declare the canvas.
        assert_eq!(
            webp(&[(b"VP8X", extended(1, 1)), (b"VP8 ", lossy(16_383, 16_383))]),
            None,
            "400 MB of planes behind a 1 × 1 canvas"
        );
        assert_eq!(
            webp(&[(b"VP8X", extended(20, 10)), (b"VP8 ", lossy(20, 10))]),
            sized(20, 10, 1)
        );
        // A frame's bitstream, after an optional `ALPH`, must declare the frame.
        let alpha_then = |width, height| {
            let mut inner = chunk(*b"ALPH", &[0; 3]);
            inner.extend(chunk(*b"VP8 ", &lossy(width, height)));
            anmf_data(0, 0, 8, 8, &inner)
        };
        let animated = |anmf| webp(&[(b"VP8X", extended(8, 8)), (b"ANMF", anmf)]);
        assert_eq!(animated(alpha_then(8, 8)), sized(8, 8, 1));
        assert_eq!(animated(alpha_then(16_383, 16_383)), None);
        assert_eq!(
            animated(anmf_data(0, 0, 8, 8, &chunk(*b"VP8L", &lossless(9, 8)))),
            None
        );
    }

    #[test]
    fn malformed_headers_have_no_size() {
        assert_eq!(image_size(ImageFormat::Png, b"\x89PNG\r\n\x1a\n"), None);
        assert_eq!(image_size(ImageFormat::Jpeg, &[0xFF, 0xD8, 0x00]), None);
        let mut cut = gif_bytes(10, 10, 2);
        cut.truncate(cut.len() - 4);
        assert_eq!(image_size(ImageFormat::Gif, &cut), None);
        assert_eq!(image_size(ImageFormat::Webp, b"RIFF\0\0\0\0WEBP"), None);
    }
}

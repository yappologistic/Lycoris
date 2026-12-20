//! The frames of an animated GIF or `WebP`, decoded one at a time and in order, for an
//! animation too long to keep whole ([`images`](super::images)): a screen recording of
//! 2,500 frames plays from the memory of a few.
//!
//! A [`Source`] keeps the encoded bytes; [`Source::frames`] starts a decoder at the first
//! frame, and each [`Frames::next_frame`] decodes the next one, already composed on the
//! frames before it as a browser shows it, in the pixel order GPUI paints (blue, green, red,
//! alpha). Decoding again from the start is how an animation loops.
//!
//! # Why not `image`'s frame iterator
//!
//! `image::AnimationDecoder::into_frames` composes frames the same way, but its iterator is
//! a `Box<dyn Iterator>` that cannot cross threads, so it cannot be kept between two waits on
//! GPUI's background executor: it would have to decode a whole animation in one go, or hold a
//! thread while it waits for the next frame to be wanted. [`Frames`] holds the readers under
//! `image` (`gif`, `image-webp`) directly and is `Send`; the GIF composition follows
//! `image`'s rule for rule, and the tests compare every frame with `image`'s. A GIF frame
//! usually changes a small patch of the picture: composing in GPUI's order means only that
//! patch is converted, not the whole picture once more for every frame.
//!
//! # Threading
//!
//! Everything here runs on the background executor: [`Source::open`] with the other checks
//! of a downloaded image, [`Frames::next_frame`] in the player's decode task
//! (`view/media/stream.rs`).

use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui::ImageFormat;
use image::RgbaImage;

use super::image_size::ImageSize;

/// How many decoded frames the player keeps: the one on screen and two decoded ahead.
pub(crate) const RING_FRAMES: usize = 3;

/// Which decoder reads a [`Source`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Gif,
    Webp,
}

/// An animation kept encoded, to be decoded a frame at a time.
pub(crate) struct Source {
    /// Tells sources apart: two may hold equal bytes.
    id: u64,
    format: Format,
    bytes: Arc<[u8]>,
    /// One frame's pixels.
    frame: ImageSize,
    /// How long the first frame is shown.
    first_delay: Duration,
}

impl std::fmt::Debug for Source {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Source")
            .field("id", &self.id)
            .field("format", &self.format)
            .field("encoded_bytes", &self.bytes.len())
            .field("frame", &self.frame)
            .finish_non_exhaustive()
    }
}

impl Source {
    /// The animation in `bytes`, whose frames are `frame` pixels each, when it can be
    /// decoded a frame at a time: a GIF or `WebP` whose first frame decodes at that size.
    pub(crate) fn open(format: ImageFormat, bytes: &[u8], frame: ImageSize) -> Option<Source> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let format = match format {
            ImageFormat::Gif => Format::Gif,
            ImageFormat::Webp => Format::Webp,
            _ => return None,
        };
        let mut source = Source {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            format,
            bytes: Arc::from(bytes),
            frame: ImageSize { frames: 1, ..frame },
            first_delay: Duration::ZERO,
        };
        source.first_delay = source.frames()?.next_frame()?.delay;
        Some(source)
    }

    /// What tells this source from every other.
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// How long the first frame is shown, as the file says (the player plays a delay too
    /// short for a browser as a browser does).
    pub(crate) fn first_delay(&self) -> Duration {
        self.first_delay
    }

    /// The bytes held while the animation plays: the encoded file, the first frame (kept as
    /// the still every loop starts from), the player's [`RING_FRAMES`] and the decoder's own
    /// canvas.
    pub(crate) fn held_bytes(&self) -> u64 {
        let frames = u64::try_from(RING_FRAMES + 2).unwrap_or(u64::MAX);
        u64::try_from(self.bytes.len())
            .unwrap_or(u64::MAX)
            .saturating_add(self.frame.decoded_bytes().saturating_mul(frames))
    }

    /// A decoder at the first frame, or `None` when the file no longer opens as an animation
    /// of this size.
    pub(crate) fn frames(&self) -> Option<Frames> {
        let reader = Cursor::new(self.bytes.clone());
        let frames = match self.format {
            Format::Gif => Frames::Gif(Box::new(GifFrames::open(reader)?)),
            Format::Webp => Frames::Webp(Box::new(WebpFrames::open(reader)?)),
        };
        (frames.size() == (self.frame.width, self.frame.height)).then_some(frames)
    }
}

/// One decoded frame: the whole picture as it is shown, not only what the frame changed.
pub(crate) struct Frame {
    /// Its pixels in GPUI's order: blue, green, red, alpha.
    pub(crate) pixels: RgbaImage,
    /// How long it is shown, as the file says.
    pub(crate) delay: Duration,
}

/// A decoder part-way through an animation (module docs).
pub(crate) enum Frames {
    Gif(Box<GifFrames>),
    Webp(Box<WebpFrames>),
}

impl Frames {
    /// Decodes the next frame; `None` after the last one, or when the rest cannot be
    /// decoded.
    pub(crate) fn next_frame(&mut self) -> Option<Frame> {
        match self {
            Frames::Gif(frames) => frames.next_frame(),
            Frames::Webp(frames) => frames.next_frame(),
        }
    }

    /// The size of every frame, in pixels.
    fn size(&self) -> (u32, u32) {
        match self {
            Frames::Gif(frames) => frames.canvas.dimensions(),
            Frames::Webp(frames) => frames.decoder.dimensions(),
        }
    }
}

/// A GIF's frames, composed as `image` composes them: a frame draws its opaque pixels over
/// what the frames before left, and then leaves its own mark as its disposal method says.
pub(crate) struct GifFrames {
    reader: gif::Decoder<Cursor<Arc<[u8]>>>,
    /// What the frames so far left behind for the next one to draw over, in GPUI's order.
    canvas: RgbaImage,
}

impl GifFrames {
    fn open(reader: Cursor<Arc<[u8]>>) -> Option<GifFrames> {
        let mut options = gif::DecodeOptions::new();
        options.set_color_output(gif::ColorOutput::RGBA);
        let reader = options.read_info(reader).ok()?;
        let canvas = RgbaImage::new(u32::from(reader.width()), u32::from(reader.height()));
        Some(GifFrames { reader, canvas })
    }

    fn next_frame(&mut self) -> Option<Frame> {
        let info = self.reader.next_frame_info().ok()??;
        let (left, top) = (usize::from(info.left), usize::from(info.top));
        let (width, height) = (usize::from(info.width), usize::from(info.height));
        let dispose = info.dispose;
        let delay = Duration::from_millis(u64::from(info.delay) * 10);
        let screen_width = usize::try_from(self.canvas.width()).ok()?;
        let screen_height = usize::try_from(self.canvas.height()).ok()?;
        // A frame reaching outside the screen is malformed (`image_size` refuses such a
        // file before it is ever opened); nothing after it is trusted.
        if width == 0 || left + width > screen_width || top + height > screen_height {
            return None;
        }
        let mut patch = vec![0; self.reader.buffer_size()];
        self.reader.read_into_buffer(&mut patch).ok()?;

        let mut shown = self.canvas.clone();
        for (row, drawn) in patch.chunks_exact(width * 4).take(height).enumerate() {
            let start = ((top + row) * screen_width + left) * 4;
            let range = start..start + width * 4;
            let shown = shown.get_mut(range.clone())?;
            let kept = self.canvas.get_mut(range)?;
            let pixels = drawn
                .as_chunks::<4>()
                .0
                .iter()
                .zip(shown.as_chunks_mut::<4>().0)
                .zip(kept.as_chunks_mut::<4>().0);
            for ((drawn, shown), kept) in pixels {
                // Alpha 0 is the frame's transparent colour: what was there shows through.
                let [red, green, blue, alpha] = *drawn;
                if alpha != 0 {
                    *shown = [blue, green, red, alpha];
                }
                match dispose {
                    // `Any` is left open by the format; viewers treat it as `Keep`.
                    gif::DisposalMethod::Any | gif::DisposalMethod::Keep => *kept = *shown,
                    gif::DisposalMethod::Background => *kept = [0; 4],
                    gif::DisposalMethod::Previous => {}
                }
            }
        }
        Some(Frame {
            pixels: shown,
            delay,
        })
    }
}

/// An animated `WebP`'s frames; `image-webp` composes them itself.
pub(crate) struct WebpFrames {
    decoder: image_webp::WebPDecoder<Cursor<Arc<[u8]>>>,
    /// How many frames were read.
    read: u32,
}

impl WebpFrames {
    fn open(reader: Cursor<Arc<[u8]>>) -> Option<WebpFrames> {
        let mut decoder = image_webp::WebPDecoder::new(reader).ok()?;
        if !decoder.is_animated() {
            return None;
        }
        // As GPUI decodes an animation it keeps whole: over nothing, not the file's colour.
        decoder.set_background_color([0, 0, 0, 0]).ok()?;
        Some(WebpFrames { decoder, read: 0 })
    }

    fn next_frame(&mut self) -> Option<Frame> {
        if self.read >= self.decoder.num_frames() {
            return None;
        }
        let (width, height) = self.decoder.dimensions();
        let (pixels, delay) = if self.decoder.has_alpha() {
            let mut pixels = RgbaImage::new(width, height);
            let delay = self.decoder.read_frame(&mut pixels).ok()?;
            (pixels, delay)
        } else {
            let mut pixels = image::RgbImage::new(width, height);
            let delay = self.decoder.read_frame(&mut pixels).ok()?;
            (image::DynamicImage::ImageRgb8(pixels).into_rgba8(), delay)
        };
        self.read += 1;
        let mut pixels = pixels;
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        Some(Frame {
            pixels,
            delay: Duration::from_millis(u64::from(delay)),
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use image::AnimationDecoder as _;

    use super::*;

    /// A patch of a GIF built by hand: where it draws, its indexed pixels, and what it
    /// leaves behind.
    pub(crate) struct Patch {
        pub(crate) left: u16,
        pub(crate) top: u16,
        pub(crate) width: u16,
        pub(crate) height: u16,
        pub(crate) pixels: Vec<u8>,
        pub(crate) dispose: gif::DisposalMethod,
        pub(crate) transparent: Option<u8>,
        /// In hundredths of a second.
        pub(crate) delay: u16,
        pub(crate) interlaced: bool,
    }

    /// A looping GIF of `width` × `height` with a palette of black, orange, green and blue,
    /// whose frames are `patches`.
    pub(crate) fn gif_of(
        width: u16,
        height: u16,
        patches: impl IntoIterator<Item = Patch>,
    ) -> Vec<u8> {
        let palette = [0, 0, 0, 255, 128, 0, 0, 200, 80, 30, 60, 220];
        let mut bytes = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut bytes, width, height, &palette).unwrap();
            encoder.set_repeat(gif::Repeat::Infinite).unwrap();
            for patch in patches {
                let frame = gif::Frame {
                    delay: patch.delay,
                    dispose: patch.dispose,
                    transparent: patch.transparent,
                    top: patch.top,
                    left: patch.left,
                    width: patch.width,
                    height: patch.height,
                    interlaced: patch.interlaced,
                    buffer: patch.pixels.into(),
                    ..gif::Frame::default()
                };
                encoder.write_frame(&frame).unwrap();
            }
        }
        bytes
    }

    /// `pixels` with red and blue exchanged: RGBA to GPUI's order, or back.
    pub(crate) fn exchanged(mut pixels: RgbaImage) -> RgbaImage {
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        pixels
    }

    /// Every frame of `bytes` as `image` decodes it, in GPUI's order, with its delay.
    pub(crate) fn reference(format: ImageFormat, bytes: &[u8]) -> Vec<(RgbaImage, Duration)> {
        let frames = if format == ImageFormat::Gif {
            image::codecs::gif::GifDecoder::new(Cursor::new(bytes))
                .unwrap()
                .into_frames()
        } else {
            let mut decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes)).unwrap();
            decoder
                .set_background_color(image::Rgba([0, 0, 0, 0]))
                .unwrap();
            decoder.into_frames()
        };
        frames
            .map(|frame| {
                let frame = frame.unwrap();
                let delay = Duration::from(frame.delay());
                (exchanged(frame.into_buffer()), delay)
            })
            .collect()
    }

    fn decoded(source: &Source) -> Vec<(RgbaImage, Duration)> {
        let mut frames = source.frames().expect("the source opens");
        std::iter::from_fn(|| frames.next_frame())
            .map(|frame| (frame.pixels, frame.delay))
            .collect()
    }

    fn open(format: ImageFormat, bytes: &[u8]) -> Source {
        let frame = super::super::image_size::image_size(format, bytes).expect("a header");
        Source::open(format, bytes, frame).expect("an animation")
    }

    /// Frames smaller than the screen, a transparent colour, every disposal method and an
    /// interlaced frame: each composed frame is `image`'s, pixel for pixel.
    #[test]
    fn gif_frames_are_composed_as_image_composes_them() {
        use gif::DisposalMethod::{Any, Background, Keep, Previous};
        let patch = |left, top, width: u16, height: u16, index: u8, dispose, transparent| Patch {
            left,
            top,
            width,
            height,
            pixels: (0..usize::from(width) * usize::from(height))
                .map(|at| if at % 3 == 0 { 0 } else { index })
                .collect(),
            dispose,
            transparent,
            delay: u16::from(index) * 3,
            interlaced: false,
        };
        let bytes = gif_of(
            12,
            9,
            [
                patch(0, 0, 12, 9, 1, Keep, None),
                patch(2, 1, 5, 4, 2, Background, Some(0)),
                patch(4, 3, 6, 5, 3, Previous, Some(0)),
                patch(1, 2, 7, 6, 1, Any, Some(0)),
                patch(0, 0, 12, 9, 2, Keep, Some(0)),
                Patch {
                    interlaced: true,
                    ..patch(3, 0, 8, 9, 3, Background, None)
                },
                patch(6, 6, 6, 3, 2, Keep, None),
            ],
        );
        let source = open(ImageFormat::Gif, &bytes);
        let ours = decoded(&source);
        let theirs = reference(ImageFormat::Gif, &bytes);
        assert_eq!(ours.len(), 7);
        assert_eq!(theirs.len(), 7);
        for (index, (ours, theirs)) in ours.iter().zip(&theirs).enumerate() {
            assert!(ours.0 == theirs.0, "frame {index} differs from image's");
            assert_eq!(ours.1, theirs.1, "frame {index}'s delay");
        }
        assert_eq!(source.first_delay(), Duration::from_millis(30));
    }

    /// The GIFs `image` itself writes (whole frames, a palette per frame).
    #[test]
    fn encoded_gif_frames_match_images_decode() {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            let frames = (0..5_u8).map(|index| {
                let pixels = RgbaImage::from_fn(16, 10, |x, y| {
                    let shade = u8::try_from((x + y * 3) % 200).unwrap() + index * 10;
                    image::Rgba([shade, 255 - shade, index * 40, 255])
                });
                image::Frame::from_parts(
                    pixels,
                    0,
                    0,
                    image::Delay::from_numer_denom_ms(40 + u32::from(index) * 10, 1),
                )
            });
            encoder.encode_frames(frames).unwrap();
        }
        let source = open(ImageFormat::Gif, &bytes);
        let ours = decoded(&source);
        assert_eq!(ours.len(), 5);
        assert_eq!(ours, reference(ImageFormat::Gif, &bytes));
    }

    /// An animated `WebP` of `frames` lossless frames of `width` × `height`, each shown
    /// 70 ms: the container around the bitstreams `image` encodes.
    pub(crate) fn webp_of(width: u32, height: u32, frames: &[RgbaImage]) -> Vec<u8> {
        fn chunk(name: [u8; 4], data: &[u8]) -> Vec<u8> {
            let mut bytes = name.to_vec();
            bytes.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
            bytes.extend_from_slice(data);
            if data.len() % 2 == 1 {
                bytes.push(0);
            }
            bytes
        }
        let le24 = |value: u32| value.to_le_bytes()[..3].to_vec();
        // VP8X: the animation and alpha flags, then the canvas size less one.
        let mut header = vec![0x12, 0, 0, 0];
        header.extend(le24(width - 1));
        header.extend(le24(height - 1));
        let mut body = b"WEBP".to_vec();
        body.extend(chunk(*b"VP8X", &header));
        // ANIM: a transparent background, looping forever.
        body.extend(chunk(*b"ANIM", &[0, 0, 0, 0, 0, 0]));
        for frame in frames {
            let mut still = Vec::new();
            image::codecs::webp::WebPEncoder::new_lossless(&mut still)
                .encode(frame, width, height, image::ExtendedColorType::Rgba8)
                .unwrap();
            // The encoder writes `RIFF size WEBP VP8L size data`.
            let bitstream = &still[12..];
            assert_eq!(&bitstream[..4], b"VP8L");
            // ANMF: at 0, 0, the size less one, 70 ms, and "do not blend, do not dispose".
            let mut data = [
                le24(0),
                le24(0),
                le24(width - 1),
                le24(height - 1),
                le24(70),
            ]
            .concat();
            data.push(0b10);
            data.extend_from_slice(bitstream);
            body.extend(chunk(*b"ANMF", &data));
        }
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
        bytes.extend(body);
        bytes
    }

    #[test]
    fn webp_frames_match_images_decode() {
        let frames: Vec<RgbaImage> = (0..4_u8)
            .map(|index| {
                RgbaImage::from_fn(9, 7, |x, y| {
                    let shade = u8::try_from(x * 20 + y * 5).unwrap();
                    image::Rgba([shade, index * 60, 255 - shade, 255 - index * 30])
                })
            })
            .collect();
        let bytes = webp_of(9, 7, &frames);
        let source = open(ImageFormat::Webp, &bytes);
        let ours = decoded(&source);
        assert_eq!(ours.len(), 4);
        assert_eq!(ours, reference(ImageFormat::Webp, &bytes));
        assert!(
            ours[2].0 == exchanged(frames[2].clone()),
            "the frame that was encoded"
        );
        assert_eq!(source.first_delay(), Duration::from_millis(70));
    }

    /// What the module is for: a decoder waits between frames on the background executor.
    #[test]
    fn a_decoder_part_way_through_crosses_threads() {
        fn sent<T: Send + 'static>(_: &T) {}
        let bytes = gif_of(2, 2, [whole(2, 2, 1), whole(2, 2, 2)]);
        let source = open(ImageFormat::Gif, &bytes);
        let mut frames = source.frames().unwrap();
        sent(&frames);
        let first = frames.next_frame().unwrap();
        let second = std::thread::spawn(move || frames.next_frame().unwrap())
            .join()
            .unwrap();
        assert!(first.pixels != second.pixels);
    }

    /// A frame covering a `width` × `height` screen in one colour of [`gif_of`]'s palette.
    pub(crate) fn whole(width: u16, height: u16, index: u8) -> Patch {
        Patch {
            left: 0,
            top: 0,
            width,
            height,
            pixels: vec![index; usize::from(width) * usize::from(height)],
            dispose: gif::DisposalMethod::Keep,
            transparent: None,
            delay: 5,
            interlaced: false,
        }
    }

    #[test]
    fn decoding_again_starts_at_the_first_frame() {
        let bytes = gif_of(3, 2, [whole(3, 2, 1), whole(3, 2, 2), whole(3, 2, 3)]);
        let source = open(ImageFormat::Gif, &bytes);
        let once = decoded(&source);
        assert_eq!(once.len(), 3);
        assert!(once == decoded(&source), "a loop decodes the same frames");
        let other = open(ImageFormat::Gif, &bytes);
        assert_ne!(source.id(), other.id(), "equal bytes, two sources");
    }

    #[test]
    fn what_cannot_be_decoded_frame_by_frame_is_no_source() {
        let bytes = gif_of(3, 2, [whole(3, 2, 1), whole(3, 2, 2)]);
        let frame = ImageSize {
            width: 3,
            height: 2,
            frames: 1,
        };
        assert!(Source::open(ImageFormat::Gif, &bytes, frame).is_some());
        let other_size = ImageSize { width: 4, ..frame };
        assert!(
            Source::open(ImageFormat::Gif, &bytes, other_size).is_none(),
            "not the size its header was read as"
        );
        assert!(Source::open(ImageFormat::Png, &bytes, frame).is_none());
        assert!(Source::open(ImageFormat::Webp, &bytes, frame).is_none());
        assert!(Source::open(ImageFormat::Gif, &bytes[..20], frame).is_none());
    }

    /// The encoded bytes, the still, the ring and the decoder's canvas.
    #[test]
    fn a_source_counts_everything_held_while_it_plays() {
        let bytes = gif_of(10, 5, [whole(10, 5, 1), whole(10, 5, 2)]);
        let source = open(ImageFormat::Gif, &bytes);
        let encoded = u64::try_from(bytes.len()).unwrap();
        assert_eq!(source.held_bytes(), encoded + 5 * (10 * 5 * 4));
    }

    /// A truncated file plays the frames it has.
    #[test]
    fn a_file_cut_short_ends_where_it_breaks() {
        let bytes = gif_of(
            4,
            4,
            [
                whole(4, 4, 1),
                whole(4, 4, 2),
                whole(4, 4, 3),
                whole(4, 4, 1),
            ],
        );
        let source = open(ImageFormat::Gif, &bytes);
        assert_eq!(decoded(&source).len(), 4);
        let frame = super::super::image_size::image_size(ImageFormat::Gif, &bytes).unwrap();
        let cut = &bytes[..bytes.len() - 12];
        let source = Source::open(ImageFormat::Gif, cut, frame).expect("its first frame is whole");
        let frames = decoded(&source);
        assert!(
            !frames.is_empty() && frames.len() < 4,
            "{} frames of a cut file",
            frames.len()
        );
    }
}

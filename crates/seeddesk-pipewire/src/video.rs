//! Raw video as a camera delivers it, and its conversion into the order a
//! window's pixels are kept in: blue, green, red and an opaque alpha byte per
//! pixel, rows of `width * 4` bytes with nothing between them. That is the
//! shell's shared-memory frame and the GPU presenter's painted texture alike.
//!
//! Webcams deliver packed 4:2:2 YUV (YUY2, sometimes UYVY), NV12 or I420 from
//! their raw modes, and some deliver RGB. Motion-JPEG, which many offer for
//! their larger sizes, is compressed and needs a decoder; it is not offered,
//! so a camera negotiates one of its raw modes instead.
//!
//! YUV is read as BT.601 with limited range, which is what V4L2 cameras send
//! for these formats when they say nothing else.

use crate::ffi::{
    SPA_CHOICE_ENUM, SPA_CHOICE_RANGE, SPA_FORMAT_MEDIA_SUBTYPE, SPA_FORMAT_MEDIA_TYPE,
    SPA_FORMAT_VIDEO_FORMAT, SPA_FORMAT_VIDEO_FRAMERATE, SPA_FORMAT_VIDEO_SIZE,
    SPA_MEDIA_SUBTYPE_RAW, SPA_MEDIA_TYPE_VIDEO, SPA_PARAM_ENUM_FORMAT, SPA_TYPE_FRACTION,
    SPA_TYPE_ID, SPA_TYPE_OBJECT_FORMAT, SPA_TYPE_RECTANGLE, SPA_VIDEO_FORMAT_BGR,
    SPA_VIDEO_FORMAT_BGRA, SPA_VIDEO_FORMAT_BGRX, SPA_VIDEO_FORMAT_I420, SPA_VIDEO_FORMAT_NV12,
    SPA_VIDEO_FORMAT_RGB, SPA_VIDEO_FORMAT_RGBA, SPA_VIDEO_FORMAT_RGBX, SPA_VIDEO_FORMAT_UYVY,
    SPA_VIDEO_FORMAT_YUY2,
};
use crate::pod::{Object, Pod};

/// The formats a camera consumer offers, most common first: the first is
/// also the default a camera fixates on when it can.
pub const CAMERA_FORMATS: [u32; 10] = [
    SPA_VIDEO_FORMAT_YUY2,
    SPA_VIDEO_FORMAT_NV12,
    SPA_VIDEO_FORMAT_I420,
    SPA_VIDEO_FORMAT_UYVY,
    SPA_VIDEO_FORMAT_BGRX,
    SPA_VIDEO_FORMAT_BGRA,
    SPA_VIDEO_FORMAT_RGBX,
    SPA_VIDEO_FORMAT_RGBA,
    SPA_VIDEO_FORMAT_BGR,
    SPA_VIDEO_FORMAT_RGB,
];

/// The size asked for when a camera offers several: a small window shows a
/// small picture, and 640×480 is the mode nearly every webcam has raw.
pub const PREFERRED_SIZE: (u32, u32) = (640, 480);
pub const LARGEST_SIDE: u32 = 4096;
pub const PREFERRED_RATE: (u32, u32) = (30, 1);
const FASTEST_RATE: (u32, u32) = (120, 1);

pub fn camera_enum_format() -> Pod {
    let mut formats = vec![CAMERA_FORMATS[0]];
    formats.extend_from_slice(&CAMERA_FORMATS);
    Pod::object(
        SPA_TYPE_OBJECT_FORMAT,
        SPA_PARAM_ENUM_FORMAT,
        &[
            (SPA_FORMAT_MEDIA_TYPE, Pod::id(SPA_MEDIA_TYPE_VIDEO)),
            (SPA_FORMAT_MEDIA_SUBTYPE, Pod::id(SPA_MEDIA_SUBTYPE_RAW)),
            (
                SPA_FORMAT_VIDEO_FORMAT,
                Pod::choice(SPA_CHOICE_ENUM, SPA_TYPE_ID, &formats),
            ),
            (
                SPA_FORMAT_VIDEO_SIZE,
                Pod::choice_of(
                    SPA_CHOICE_RANGE,
                    SPA_TYPE_RECTANGLE,
                    2,
                    &[
                        PREFERRED_SIZE.0,
                        PREFERRED_SIZE.1,
                        1,
                        1,
                        LARGEST_SIDE,
                        LARGEST_SIDE,
                    ],
                ),
            ),
            (
                SPA_FORMAT_VIDEO_FRAMERATE,
                Pod::choice_of(
                    SPA_CHOICE_RANGE,
                    SPA_TYPE_FRACTION,
                    2,
                    &[
                        PREFERRED_RATE.0,
                        PREFERRED_RATE.1,
                        0,
                        1,
                        FASTEST_RATE.0,
                        FASTEST_RATE.1,
                    ],
                ),
            ),
        ],
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoFormat {
    pub format: u32,
    pub width: u32,
    pub height: u32,
}

/// What a camera fixed, if it is raw video in a format and size this consumer
/// offered. `words` is the whole `Format` pod, header included.
pub fn negotiated(words: &[u32]) -> Option<VideoFormat> {
    let object = Object::read(words)?;
    if object.kind != SPA_TYPE_OBJECT_FORMAT {
        return None;
    }
    let fixed_id = |key| object.only(key)?.and_then(|property| property.fixed_id());
    if fixed_id(SPA_FORMAT_MEDIA_TYPE)? != SPA_MEDIA_TYPE_VIDEO
        || fixed_id(SPA_FORMAT_MEDIA_SUBTYPE)? != SPA_MEDIA_SUBTYPE_RAW
    {
        return None;
    }
    let format =
        fixed_id(SPA_FORMAT_VIDEO_FORMAT).filter(|format| CAMERA_FORMATS.contains(format))?;
    let (width, height) = object
        .only(SPA_FORMAT_VIDEO_SIZE)??
        .fixed_rectangle()
        .filter(|(width, height)| {
            (1..=LARGEST_SIDE).contains(width) && (1..=LARGEST_SIDE).contains(height)
        })?;
    Some(VideoFormat {
        format,
        width,
        height,
    })
}

#[derive(Clone, Copy, Debug)]
pub struct Plane<'a> {
    pub bytes: &'a [u8],
    pub stride: usize,
}

impl VideoFormat {
    pub const fn planes(self) -> usize {
        match self.format {
            SPA_VIDEO_FORMAT_NV12 => 2,
            SPA_VIDEO_FORMAT_I420 => 3,
            _ => 1,
        }
    }

    /// The bytes one row of the first plane holds, with no padding.
    pub fn row_bytes(self) -> usize {
        let width = self.width as usize;
        match self.format {
            SPA_VIDEO_FORMAT_YUY2 | SPA_VIDEO_FORMAT_UYVY => width.div_ceil(2) * 4,
            SPA_VIDEO_FORMAT_NV12 | SPA_VIDEO_FORMAT_I420 => width,
            SPA_VIDEO_FORMAT_RGB | SPA_VIDEO_FORMAT_BGR => width * 3,
            _ => width * 4,
        }
    }

    /// Splits a single-buffer camera frame into contiguous planes, assuming chroma rows are half
    /// luma width and count.
    /// Pass the buffer's luma `stride`, or `0` when rows are unpadded.
    pub fn planes_in_block(self, block: &[u8], stride: usize) -> Option<Vec<Plane<'_>>> {
        let stride = if stride == 0 {
            self.row_bytes()
        } else {
            stride
        };
        let height = self.height as usize;
        let chroma_rows = height.div_ceil(2);
        match self.format {
            SPA_VIDEO_FORMAT_NV12 => {
                let luma = stride.checked_mul(height)?;
                Some(vec![
                    Plane {
                        bytes: block.get(..luma)?,
                        stride,
                    },
                    Plane {
                        bytes: block.get(luma..)?,
                        stride,
                    },
                ])
            }
            SPA_VIDEO_FORMAT_I420 => {
                let luma = stride.checked_mul(height)?;
                let chroma_stride = stride.div_ceil(2);
                let chroma = chroma_stride.checked_mul(chroma_rows)?;
                Some(vec![
                    Plane {
                        bytes: block.get(..luma)?,
                        stride,
                    },
                    Plane {
                        bytes: block.get(luma..luma.checked_add(chroma)?)?,
                        stride: chroma_stride,
                    },
                    Plane {
                        bytes: block.get(luma.checked_add(chroma)?..)?,
                        stride: chroma_stride,
                    },
                ])
            }
            _ => Some(vec![Plane {
                bytes: block,
                stride,
            }]),
        }
    }

    /// Converts planes into opaque BGRA rows (`width * 4` bytes), replacing `out`.
    /// Returns `false` and leaves `out` untouched if any plane is too short or rows overlap.
    pub fn convert(self, planes: &[Plane<'_>], out: &mut Vec<u8>) -> bool {
        let (width, height) = (self.width as usize, self.height as usize);
        let chroma_width = width.div_ceil(2);
        let chroma_rows = height.div_ceil(2);
        let fits = |plane: &Plane<'_>, row: usize, rows: usize| {
            plane.stride >= row
                && rows
                    .checked_sub(1)
                    .and_then(|last| last.checked_mul(plane.stride))
                    .and_then(|start| start.checked_add(row))
                    .is_some_and(|needed| plane.bytes.len() >= needed)
        };
        let usable = planes.len() >= self.planes()
            && match self.format {
                SPA_VIDEO_FORMAT_NV12 => {
                    fits(&planes[0], width, height)
                        && fits(&planes[1], chroma_width * 2, chroma_rows)
                }
                SPA_VIDEO_FORMAT_I420 => {
                    fits(&planes[0], width, height)
                        && fits(&planes[1], chroma_width, chroma_rows)
                        && fits(&planes[2], chroma_width, chroma_rows)
                }
                _ => fits(&planes[0], self.row_bytes(), height),
            };
        if !usable || width == 0 || height == 0 {
            return false;
        }
        out.clear();
        out.resize(width * height * 4, 0);
        for (y, row) in out.chunks_exact_mut(width * 4).enumerate() {
            fn line<'a>(plane: &Plane<'a>, index: usize) -> &'a [u8] {
                &plane.bytes[index * plane.stride..]
            }
            match self.format {
                SPA_VIDEO_FORMAT_YUY2 | SPA_VIDEO_FORMAT_UYVY => {
                    let source = line(&planes[0], y);
                    let (y0, u, y1, v) = if self.format == SPA_VIDEO_FORMAT_YUY2 {
                        (0, 1, 2, 3)
                    } else {
                        (1, 0, 3, 2)
                    };
                    for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let pair = &source[(x / 2) * 4..];
                        let luma = if x % 2 == 0 { pair[y0] } else { pair[y1] };
                        pixel.copy_from_slice(&bgra_of_yuv(luma, pair[u], pair[v]));
                    }
                }
                SPA_VIDEO_FORMAT_NV12 => {
                    let luma = line(&planes[0], y);
                    let chroma = line(&planes[1], y / 2);
                    for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let at = (x / 2) * 2;
                        pixel.copy_from_slice(&bgra_of_yuv(luma[x], chroma[at], chroma[at + 1]));
                    }
                }
                SPA_VIDEO_FORMAT_I420 => {
                    let luma = line(&planes[0], y);
                    let (u, v) = (line(&planes[1], y / 2), line(&planes[2], y / 2));
                    for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        pixel.copy_from_slice(&bgra_of_yuv(luma[x], u[x / 2], v[x / 2]));
                    }
                }
                SPA_VIDEO_FORMAT_RGB | SPA_VIDEO_FORMAT_BGR => {
                    let source = line(&planes[0], y);
                    let red_first = self.format == SPA_VIDEO_FORMAT_RGB;
                    for (pixel, rgb) in row
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .zip(source.as_chunks::<3>().0)
                    {
                        let (red, blue) = if red_first {
                            (rgb[0], rgb[2])
                        } else {
                            (rgb[2], rgb[0])
                        };
                        pixel.copy_from_slice(&[blue, rgb[1], red, 0xff]);
                    }
                }
                _ => {
                    let source = line(&planes[0], y);
                    let red_first =
                        matches!(self.format, SPA_VIDEO_FORMAT_RGBX | SPA_VIDEO_FORMAT_RGBA);
                    for (pixel, four) in row
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .zip(source.as_chunks::<4>().0)
                    {
                        let (red, blue) = if red_first {
                            (four[0], four[2])
                        } else {
                            (four[2], four[0])
                        };
                        // A camera's picture is opaque whatever its fourth
                        // byte holds.
                        pixel.copy_from_slice(&[blue, four[1], red, 0xff]);
                    }
                }
            }
        }
        true
    }
}

/// One BT.601 limited-range sample as opaque BGRA, in the integer form the
/// standard's coefficients are usually written in.
fn bgra_of_yuv(y: u8, u: u8, v: u8) -> [u8; 4] {
    let c = 298 * (i32::from(y) - 16);
    let d = i32::from(u) - 128;
    let e = i32::from(v) - 128;
    let channel = |value: i32| ((value + 128) >> 8).clamp(0, 255) as u8;
    [
        channel(c + 516 * d),
        channel(c - 100 * d - 208 * e),
        channel(c + 409 * e),
        0xff,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ffi::{SPA_CHOICE_NONE, SPA_PARAM_FORMAT, SPA_TYPE_CHOICE, SPA_TYPE_OBJECT};

    const WHITE: [u8; 4] = [255, 255, 255, 255];
    const BLACK: [u8; 4] = [0, 0, 0, 255];

    fn fixed(format: u32, width: u32, height: u32) -> Vec<u32> {
        Pod::object(
            SPA_TYPE_OBJECT_FORMAT,
            SPA_PARAM_FORMAT,
            &[
                (SPA_FORMAT_MEDIA_TYPE, Pod::id(SPA_MEDIA_TYPE_VIDEO)),
                (SPA_FORMAT_MEDIA_SUBTYPE, Pod::id(SPA_MEDIA_SUBTYPE_RAW)),
                (
                    SPA_FORMAT_VIDEO_FORMAT,
                    Pod::choice(SPA_CHOICE_NONE, SPA_TYPE_ID, &[format, format]),
                ),
                (SPA_FORMAT_VIDEO_SIZE, Pod::rectangle(width, height)),
                (SPA_FORMAT_VIDEO_FRAMERATE, Pod::fraction(30, 1)),
            ],
        )
        .words
    }

    #[test]
    fn the_offer_is_one_raw_video_object_with_ranges_and_a_preferred_mode() {
        let pod = camera_enum_format();
        let object = Object::read(&pod.words).unwrap();
        assert_eq!(pod.words[1], SPA_TYPE_OBJECT);
        assert_eq!(
            (object.kind, object.id),
            (SPA_TYPE_OBJECT_FORMAT, SPA_PARAM_ENUM_FORMAT)
        );
        let format = object.only(SPA_FORMAT_VIDEO_FORMAT).unwrap().unwrap();
        assert_eq!(format.kind, SPA_TYPE_CHOICE);
        assert_eq!(&format.body[..4], &[SPA_CHOICE_ENUM, 0, 4, SPA_TYPE_ID]);
        assert_eq!(format.body[4], SPA_VIDEO_FORMAT_YUY2, "the default");
        assert_eq!(&format.body[5..15], &CAMERA_FORMATS);
        let size = object.only(SPA_FORMAT_VIDEO_SIZE).unwrap().unwrap();
        assert_eq!(
            &size.body[..10],
            &[
                SPA_CHOICE_RANGE,
                0,
                8,
                SPA_TYPE_RECTANGLE,
                640,
                480,
                1,
                1,
                4096,
                4096
            ]
        );
        let rate = object.only(SPA_FORMAT_VIDEO_FRAMERATE).unwrap().unwrap();
        assert_eq!(
            &rate.body[..10],
            &[
                SPA_CHOICE_RANGE,
                0,
                8,
                SPA_TYPE_FRACTION,
                30,
                1,
                0,
                1,
                120,
                1
            ]
        );
    }

    #[test]
    fn a_fixed_format_is_read_back_only_when_it_was_offered() {
        assert_eq!(
            negotiated(&fixed(SPA_VIDEO_FORMAT_YUY2, 640, 480)),
            Some(VideoFormat {
                format: SPA_VIDEO_FORMAT_YUY2,
                width: 640,
                height: 480
            })
        );
        // Motion-JPEG is "encoded", subtype 0x30001 in SPA; never offered.
        let mut jpeg = fixed(SPA_VIDEO_FORMAT_YUY2, 640, 480);
        let subtype = jpeg
            .windows(4)
            .position(|window| window == [SPA_FORMAT_MEDIA_SUBTYPE, 0, 4, SPA_TYPE_ID])
            .unwrap();
        jpeg[subtype + 4] = 0x30001;
        assert_eq!(negotiated(&jpeg), None);
        assert_eq!(
            negotiated(&fixed(25, 640, 480)),
            None,
            "GRAY8 was not offered"
        );
        assert_eq!(negotiated(&fixed(SPA_VIDEO_FORMAT_NV12, 0, 480)), None);
        assert_eq!(negotiated(&fixed(SPA_VIDEO_FORMAT_NV12, 8192, 480)), None);
        let words = fixed(SPA_VIDEO_FORMAT_NV12, 4, 2);
        assert_eq!(negotiated(&words[..words.len() - 2]), None);
        // A size still negotiable is not a fixed size.
        let open = Pod::object(
            SPA_TYPE_OBJECT_FORMAT,
            SPA_PARAM_FORMAT,
            &[
                (SPA_FORMAT_MEDIA_TYPE, Pod::id(SPA_MEDIA_TYPE_VIDEO)),
                (SPA_FORMAT_MEDIA_SUBTYPE, Pod::id(SPA_MEDIA_SUBTYPE_RAW)),
                (SPA_FORMAT_VIDEO_FORMAT, Pod::id(SPA_VIDEO_FORMAT_NV12)),
                (
                    SPA_FORMAT_VIDEO_SIZE,
                    Pod::choice_of(SPA_CHOICE_RANGE, SPA_TYPE_RECTANGLE, 2, &[4, 2, 1, 1, 8, 8]),
                ),
            ],
        );
        assert_eq!(negotiated(&open.words), None);
    }

    fn format(format: u32, width: u32, height: u32) -> VideoFormat {
        VideoFormat {
            format,
            width,
            height,
        }
    }

    #[test]
    fn packed_yuv_is_converted_pair_by_pair_with_padded_rows() {
        // Three pixels wide: the last pair's second sample is padding. Each
        // row carries two bytes of stride padding after its pairs.
        let yuy2 = [
            235, 128, 16, 128, 235, 128, 0xEE, 128, 0, 0, 16, 128, 235, 128, 16, 128, 0xEE, 128, 0,
            0,
        ];
        let video = format(SPA_VIDEO_FORMAT_YUY2, 3, 2);
        let planes = video.planes_in_block(&yuy2, 10).unwrap();
        let mut out = Vec::new();
        assert!(video.convert(&planes, &mut out));
        assert_eq!(out, [WHITE, BLACK, WHITE, BLACK, WHITE, BLACK].concat());
        let uyvy = [128, 235, 128, 16];
        let video = format(SPA_VIDEO_FORMAT_UYVY, 2, 1);
        assert!(video.convert(&video.planes_in_block(&uyvy, 0).unwrap(), &mut out));
        assert_eq!(out, [WHITE, BLACK].concat());
    }

    #[test]
    fn chroma_moves_colour_the_way_bt601_says() {
        // Full red in BT.601 limited range is close to Y 81, U 90, V 240.
        let [blue, green, red, alpha] = bgra_of_yuv(81, 90, 240);
        assert!(
            red > 250 && green < 5 && blue < 5 && alpha == 255,
            "{red} {green} {blue}"
        );
        assert_eq!(bgra_of_yuv(16, 128, 128), BLACK);
        assert_eq!(bgra_of_yuv(235, 128, 128), WHITE);
        assert_eq!(bgra_of_yuv(255, 255, 255)[3], 255);
    }

    #[test]
    fn planar_yuv_shares_each_chroma_sample_between_four_pixels() {
        // Three by three: two chroma rows and columns, rounded up. Luma rows
        // are padded to four bytes.
        let video = format(SPA_VIDEO_FORMAT_NV12, 3, 3);
        let mut block = vec![235, 16, 235, 0, 16, 235, 16, 0, 235, 235, 235, 0];
        block.extend_from_slice(&[128; 8]);
        let mut out = Vec::new();
        assert!(video.convert(&video.planes_in_block(&block, 4).unwrap(), &mut out));
        assert_eq!(
            out,
            [WHITE, BLACK, WHITE, BLACK, WHITE, BLACK, WHITE, WHITE, WHITE].concat()
        );
        let video = format(SPA_VIDEO_FORMAT_I420, 2, 2);
        let block = [235, 16, 16, 235, 128, 128];
        assert!(video.convert(&video.planes_in_block(&block, 0).unwrap(), &mut out));
        assert_eq!(out, [WHITE, BLACK, BLACK, WHITE].concat());
        // Planes handed over separately, as a buffer of several blocks does.
        let (luma, u, v) = ([235_u8, 16, 0, 0, 16, 235], [128_u8], [128_u8]);
        let planes = [
            Plane {
                bytes: &luma,
                stride: 4,
            },
            Plane {
                bytes: &u,
                stride: 1,
            },
            Plane {
                bytes: &v,
                stride: 1,
            },
        ];
        assert!(video.convert(&planes, &mut out));
        assert_eq!(out, [WHITE, BLACK, BLACK, WHITE].concat());
    }

    #[test]
    fn rgb_layouts_are_reordered_and_made_opaque() {
        let rgb = [1, 2, 3, 4, 5, 6, 0xEE];
        let mut out = Vec::new();
        let video = format(SPA_VIDEO_FORMAT_RGB, 2, 1);
        assert!(video.convert(&video.planes_in_block(&rgb, 7).unwrap(), &mut out));
        assert_eq!(out, [3, 2, 1, 255, 6, 5, 4, 255]);
        let video = format(SPA_VIDEO_FORMAT_BGR, 2, 1);
        assert!(video.convert(&video.planes_in_block(&rgb, 0).unwrap(), &mut out));
        assert_eq!(out, [1, 2, 3, 255, 4, 5, 6, 255]);
        let four = [1, 2, 3, 4, 5, 6, 7, 8];
        for (kind, expected) in [
            (SPA_VIDEO_FORMAT_RGBA, [3, 2, 1, 255, 7, 6, 5, 255]),
            (SPA_VIDEO_FORMAT_RGBX, [3, 2, 1, 255, 7, 6, 5, 255]),
            (SPA_VIDEO_FORMAT_BGRA, [1, 2, 3, 255, 5, 6, 7, 255]),
            (SPA_VIDEO_FORMAT_BGRX, [1, 2, 3, 255, 5, 6, 7, 255]),
        ] {
            let video = format(kind, 2, 1);
            assert!(video.convert(&video.planes_in_block(&four, 0).unwrap(), &mut out));
            assert_eq!(out, expected, "{kind}");
        }
    }

    #[test]
    fn frames_too_short_for_their_size_are_refused_untouched() {
        let video = format(SPA_VIDEO_FORMAT_YUY2, 4, 2);
        let mut out = vec![9; 3];
        let short = [0_u8; 15];
        assert!(!video.convert(&video.planes_in_block(&short, 0).unwrap(), &mut out));
        assert_eq!(out, [9; 3]);
        // A stride shorter than a row would read one row into the next.
        let block = [0_u8; 32];
        assert!(!video.convert(&video.planes_in_block(&block, 4).unwrap(), &mut out));
        let video = format(SPA_VIDEO_FORMAT_NV12, 4, 4);
        assert!(video.planes_in_block(&[0; 8], 4).is_none());
        assert!(!video.convert(&video.planes_in_block(&[0; 20], 4).unwrap(), &mut out));
        let video = format(SPA_VIDEO_FORMAT_I420, 4, 4);
        assert!(!video.convert(&video.planes_in_block(&[0; 24], 0).unwrap()[..1], &mut out));
        assert!(video.planes_in_block(&[0; 16], 0).is_none());
    }
}

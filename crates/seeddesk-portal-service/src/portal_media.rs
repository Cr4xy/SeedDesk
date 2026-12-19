//! The screen-share media producer: one helper process per approved capture,
//! reading the broker's top-down RGBA frames from standard input and offering
//! them as one PipeWire video source. Pixels are 8-bit canonical sRGB, before
//! physical-output ICC, temperature, zoom or theme presentation effects. The
//! offered RGB layouts retain full-range samples and the sRGB transfer curve;
//! metadata describes the source and does not promise consumer color management.
//!
//! It replaced a `gst-launch-1.0 … ! pipewiresink mode=provide` pipeline. That
//! sink drove the graph itself and received the buffers a consumer returned
//! only during a cycle its own next push started, so once every link buffer
//! was out at the same moment it waited for a free buffer that only a push
//! could return: a consumer slower than the producer stopped receiving for
//! good (`portal::tests::a_slow_consumer_keeps_receiving_samples`).
//! Here every frame starts a cycle whether or not a buffer is free, so
//! returned buffers always come back, and a frame that finds none is dropped.
//!
//! libpipewire is loaded at run time through `seeddesk_pipewire`, which every
//! SeedDesk PipeWire client shares; no build host needs its development files.

use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    io::{self, Read},
    ptr,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Mutex,
    },
};

use seeddesk_pipewire::{ffi::*, pod::Object, pod::Pod};

/// The helper mode of the desktop binary: `<argument> <capture> <width>
/// <height> <frames per second>`, frames on standard input.
pub const PRODUCER_ARGUMENT: &str = "--seeddesk-portal-media-producer";

/// The link buffers a consumer may hold. Enough for a consumer to keep one
/// sample while the next arrives; a slow one only makes this producer drop.
const BUFFERS_DEFAULT: u32 = 4;
const BUFFERS_MIN: u32 = 2;
const BUFFERS_MAX: u32 = 8;

/// The formats offered, the broker's own first. RGBx/BGRx carry the same
/// bytes with the alpha channel ignored.
const OFFERED_FORMATS: [u32; 4] = [
    SPA_VIDEO_FORMAT_RGBA,
    SPA_VIDEO_FORMAT_BGRA,
    SPA_VIDEO_FORMAT_RGBX,
    SPA_VIDEO_FORMAT_BGRX,
];

fn enum_format(width: u32, height: u32, frames_per_second: u32) -> Pod {
    Pod::object(
        SPA_TYPE_OBJECT_FORMAT,
        SPA_PARAM_ENUM_FORMAT,
        &[
            (SPA_FORMAT_MEDIA_TYPE, Pod::id(SPA_MEDIA_TYPE_VIDEO)),
            (SPA_FORMAT_MEDIA_SUBTYPE, Pod::id(SPA_MEDIA_SUBTYPE_RAW)),
            (
                SPA_FORMAT_VIDEO_FORMAT,
                Pod::choice(
                    SPA_CHOICE_ENUM,
                    SPA_TYPE_ID,
                    &[
                        OFFERED_FORMATS[0],
                        OFFERED_FORMATS[0],
                        OFFERED_FORMATS[1],
                        OFFERED_FORMATS[2],
                        OFFERED_FORMATS[3],
                    ],
                ),
            ),
            (SPA_FORMAT_VIDEO_SIZE, Pod::rectangle(width, height)),
            (
                SPA_FORMAT_VIDEO_FRAMERATE,
                Pod::fraction(frames_per_second, 1),
            ),
            (
                SPA_FORMAT_VIDEO_COLOR_RANGE,
                Pod::id(SPA_VIDEO_COLOR_RANGE_0_255),
            ),
            (
                SPA_FORMAT_VIDEO_COLOR_MATRIX,
                Pod::id(SPA_VIDEO_COLOR_MATRIX_RGB),
            ),
            (
                SPA_FORMAT_VIDEO_TRANSFER_FUNCTION,
                Pod::id(SPA_VIDEO_TRANSFER_SRGB),
            ),
            (
                SPA_FORMAT_VIDEO_COLOR_PRIMARIES,
                Pod::id(SPA_VIDEO_COLOR_PRIMARIES_BT709),
            ),
        ],
    )
}

fn buffers(width: u32, height: u32) -> Pod {
    let stride = width * 4;
    Pod::object(
        SPA_TYPE_OBJECT_PARAM_BUFFERS,
        SPA_PARAM_BUFFERS,
        &[
            (
                SPA_PARAM_BUFFERS_BUFFERS,
                Pod::choice(
                    SPA_CHOICE_RANGE,
                    SPA_TYPE_INT,
                    &[BUFFERS_DEFAULT, BUFFERS_MIN, BUFFERS_MAX],
                ),
            ),
            (SPA_PARAM_BUFFERS_BLOCKS, Pod::int(1)),
            (SPA_PARAM_BUFFERS_SIZE, Pod::int(stride * height)),
            (SPA_PARAM_BUFFERS_STRIDE, Pod::int(stride)),
            (
                SPA_PARAM_BUFFERS_DATA_TYPE,
                Pod::choice(
                    SPA_CHOICE_FLAGS,
                    SPA_TYPE_INT,
                    &[(1 << SPA_DATA_MEM_PTR) | (1 << SPA_DATA_MEM_FD)],
                ),
            ),
        ],
    )
}

/// A header meta on every buffer: the sample's presentation time and
/// sequence number, which a consumer such as `pipewiresrc` timestamps from.
fn header_meta() -> Pod {
    Pod::object(
        SPA_TYPE_OBJECT_PARAM_META,
        SPA_PARAM_META,
        &[
            (SPA_PARAM_META_TYPE, Pod::id(SPA_META_HEADER)),
            (
                SPA_PARAM_META_SIZE,
                Pod::int(std::mem::size_of::<SpaMetaHeader>() as u32),
            ),
        ],
    )
}

/// The video format a negotiated `Format` object fixed, if it is one this
/// producer offered. `words` is the whole pod, header included.
fn negotiated_format(words: &[u32]) -> Option<u32> {
    let object = Object::read(words)?;
    if object.kind != SPA_TYPE_OBJECT_FORMAT {
        return None;
    }
    let mut format = None;
    let mut seen = [false; 5];
    for property in &object.properties {
        let field = match property.key {
            SPA_FORMAT_VIDEO_FORMAT => Some((0, None)),
            SPA_FORMAT_VIDEO_COLOR_RANGE => Some((1, Some(SPA_VIDEO_COLOR_RANGE_0_255))),
            SPA_FORMAT_VIDEO_COLOR_MATRIX => Some((2, Some(SPA_VIDEO_COLOR_MATRIX_RGB))),
            SPA_FORMAT_VIDEO_TRANSFER_FUNCTION => Some((3, Some(SPA_VIDEO_TRANSFER_SRGB))),
            SPA_FORMAT_VIDEO_COLOR_PRIMARIES => Some((4, Some(SPA_VIDEO_COLOR_PRIMARIES_BT709))),
            _ => None,
        };
        if let Some((index, expected)) = field {
            if seen[index] {
                return None;
            }
            seen[index] = true;
            let value = property.fixed_id()?;
            if let Some(expected) = expected {
                if value != expected {
                    return None;
                }
            } else {
                format = OFFERED_FORMATS.contains(&value).then_some(value);
            }
        }
    }
    // Legacy consumers may omit color fields. Any explicit field, even after
    // VIDEO_FORMAT, must agree with the sole colorimetry we offered.
    format
}

/// Writes one top-down RGBA frame into `destination` in `format`.
fn convert(frame: &[u8], format: u32, destination: &mut [u8]) {
    let length = frame.len().min(destination.len());
    let (source, target) = (&frame[..length], &mut destination[..length]);
    match format {
        SPA_VIDEO_FORMAT_BGRA | SPA_VIDEO_FORMAT_BGRX => {
            for (pixel, out) in source
                .as_chunks::<4>()
                .0
                .iter()
                .zip(target.as_chunks_mut::<4>().0)
            {
                *out = [pixel[2], pixel[1], pixel[0], pixel[3]];
            }
        }
        _ => target.copy_from_slice(source),
    }
}

/// PipeWire callbacks run with the thread-loop lock held; the frame reader must hold that lock when
/// touching the stream.
struct Shared {
    library: Library,
    stream: *mut c_void,
    width: u32,
    height: u32,
    format: AtomicU32,
    failed: AtomicBool,
    latest: Mutex<Vec<u8>>,
    /// Frames that found no free buffer since the last one delivered.
    dropped: AtomicU32,
    sequence: std::sync::atomic::AtomicU64,
}

unsafe extern "C" fn on_state_changed(
    data: *mut c_void,
    _old: c_int,
    state: c_int,
    error: *const c_char,
) {
    // SAFETY: `data` is the `Shared` registered with the stream; it outlives
    // the stream.
    let shared = unsafe { &*data.cast::<Shared>() };
    if state == PW_STREAM_STATE_ERROR {
        let reason = if error.is_null() {
            "unknown".into()
        } else {
            // SAFETY: PipeWire passes a NUL-terminated error string.
            unsafe { CStr::from_ptr(error) }.to_string_lossy()
        };
        eprintln!("portal media producer: stream error: {reason}");
        shared.failed.store(true, Ordering::Release);
    }
}

unsafe extern "C" fn on_param_changed(data: *mut c_void, id: u32, param: *const SpaPod) {
    if id != SPA_PARAM_FORMAT || param.is_null() {
        return;
    }
    // SAFETY: `data` is the registered `Shared`; `param` is a complete pod
    // whose header states its body size.
    let shared = unsafe { &*data.cast::<Shared>() };
    let words = unsafe {
        let size = (*param).size as usize + 8;
        std::slice::from_raw_parts(param.cast::<u32>(), size / 4)
    };
    let Some(format) = negotiated_format(words) else {
        eprintln!("portal media producer: a consumer negotiated a format it was not offered");
        shared.failed.store(true, Ordering::Release);
        return;
    };
    shared.format.store(format, Ordering::Release);
    let buffers = buffers(shared.width, shared.height).aligned();
    let meta = header_meta().aligned();
    let pointers = [
        buffers.as_ptr().cast::<SpaPod>(),
        meta.as_ptr().cast::<SpaPod>(),
    ];
    // SAFETY: the stream is live and the lock is held by PipeWire's caller;
    // the pods outlive the call, which copies them.
    unsafe { (shared.library.stream_update_params)(shared.stream, pointers.as_ptr(), 2) };
}

unsafe extern "C" fn on_process(data: *mut c_void) {
    // SAFETY: `data` is the registered `Shared`.
    let shared = unsafe { &*data.cast::<Shared>() };
    // SAFETY: called on the loop thread for this live stream.
    let buffer = unsafe { (shared.library.stream_dequeue_buffer)(shared.stream) };
    if buffer.is_null() {
        // Every buffer is still with the consumer. This cycle returns the
        // ones it has finished with; the frame is dropped, never waited for.
        shared.dropped.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let sequence = shared.sequence.fetch_add(1, Ordering::Relaxed);
    let dropped = shared.dropped.swap(0, Ordering::Relaxed);
    if dropped >= 30 {
        eprintln!("portal media producer: a slow consumer cost {dropped} frames");
    }
    // SAFETY: a dequeued pw_buffer points at its spa_buffer, whose first
    // data block was mapped by PW_STREAM_FLAG_MAP_BUFFERS.
    unsafe {
        let spa = &mut *(*buffer).buffer;
        let metas = if spa.metas.is_null() {
            &mut []
        } else {
            std::slice::from_raw_parts_mut(spa.metas, spa.n_metas as usize)
        };
        for meta in metas.iter_mut() {
            if meta.kind == SPA_META_HEADER
                && meta.size as usize >= std::mem::size_of::<SpaMetaHeader>()
                && !meta.data.is_null()
            {
                let pts = seeddesk_core::clock::measurement_monotonic().as_nanos();
                meta.data
                    .cast::<SpaMetaHeader>()
                    .write_unaligned(SpaMetaHeader {
                        flags: 0,
                        offset: 0,
                        pts: i64::try_from(pts).unwrap_or(i64::MAX),
                        dts_offset: 0,
                        seq: sequence,
                    });
            }
        }
        if spa.n_datas > 0 && !spa.datas.is_null() {
            let block = &mut *spa.datas;
            let stride = shared.width * 4;
            let size = stride * shared.height;
            let chunk = &mut *block.chunk;
            if !block.data.is_null() && block.maxsize >= size {
                let destination =
                    std::slice::from_raw_parts_mut(block.data.cast::<u8>(), size as usize);
                let latest = shared
                    .latest
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                convert(&latest, shared.format.load(Ordering::Acquire), destination);
                chunk.offset = 0;
                chunk.size = size;
                chunk.stride = stride as i32;
            } else {
                chunk.size = 0;
            }
        }
        (shared.library.stream_queue_buffer)(shared.stream, buffer);
    }
}

/// Runs the producer until the broker closes its frame pipe (success) or the
/// stream fails.
pub fn run(capture: u64, width: u32, height: u32, frames_per_second: u32) -> Result<(), String> {
    if width == 0 || height == 0 || frames_per_second == 0 {
        return Err("invalid fixed video shape or rate".to_owned());
    }
    // SPA buffer size and stride are signed 32-bit integers.
    let frame_bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(4))
        .and_then(|bytes| i32::try_from(bytes).ok())
        .and_then(|bytes| usize::try_from(bytes).ok())
        .ok_or_else(|| "frame exceeds the native buffer representation".to_owned())?;
    let library = Library::load()?;
    // SAFETY: pw_init accepts null arguments.
    unsafe { (library.init)(ptr::null_mut(), ptr::null_mut()) };
    // SAFETY: a constant name and no properties.
    let thread_loop =
        unsafe { (library.thread_loop_new)(c"seeddesk-capture".as_ptr(), ptr::null()) };
    if thread_loop.is_null() {
        return Err("the PipeWire loop could not be created".to_owned());
    }
    let properties = CString::new(format!(
        "media.class=Video/Source node.name=seeddesk-capture-{capture} \
         node.description=SeedDesk media.type=Video media.category=Capture"
    ))
    .map_err(|_| "invalid stream properties".to_owned())?;
    let shared = Box::into_raw(Box::new(Shared {
        library,
        stream: ptr::null_mut(),
        width,
        height,
        format: AtomicU32::new(SPA_VIDEO_FORMAT_RGBA),
        failed: AtomicBool::new(false),
        latest: Mutex::new(vec![0; frame_bytes]),
        dropped: AtomicU32::new(0),
        sequence: std::sync::atomic::AtomicU64::new(0),
    }));
    let events = StreamEvents {
        state_changed: Some(on_state_changed),
        param_changed: Some(on_param_changed),
        process: Some(on_process),
        ..StreamEvents::none()
    };
    // SAFETY: `shared` stays allocated until after the stream is destroyed
    // below; `events` and the parameter pod outlive every call that reads
    // them; the loop has not started, so nothing else touches the stream.
    let outcome = unsafe {
        let library = &(*shared).library;
        let stream = (library.stream_new_simple)(
            (library.thread_loop_get_loop)(thread_loop),
            c"seeddesk-capture".as_ptr(),
            (library.properties_new_string)(properties.as_ptr()),
            &events,
            shared.cast(),
        );
        if stream.is_null() {
            (library.thread_loop_destroy)(thread_loop);
            drop(Box::from_raw(shared));
            return Err("the PipeWire stream could not be created".to_owned());
        }
        (*shared).stream = stream;
        let format = enum_format(width, height, frames_per_second).aligned();
        let params = [format.as_ptr().cast::<SpaPod>()];
        let connected = (library.stream_connect)(
            stream,
            PW_DIRECTION_OUTPUT,
            PW_ID_ANY,
            PW_STREAM_FLAG_DRIVER | PW_STREAM_FLAG_MAP_BUFFERS,
            params.as_ptr(),
            1,
        );
        if connected < 0 || (library.thread_loop_start)(thread_loop) < 0 {
            Err("the PipeWire stream could not connect".to_owned())
        } else {
            forward_frames(&*shared, thread_loop, frame_bytes)
        }
    };
    // SAFETY: stopping the loop first means no callback runs while the
    // stream and `shared` are released.
    unsafe {
        let library = &(*shared).library;
        (library.thread_loop_stop)(thread_loop);
        (library.stream_destroy)((*shared).stream);
        (library.thread_loop_destroy)(thread_loop);
        drop(Box::from_raw(shared));
    }
    outcome
}

/// Reads whole frames from standard input and starts one graph cycle for
/// each: the cycle returns the buffers a consumer finished with and, when one
/// is free, delivers the newest frame.
fn forward_frames(
    shared: &Shared,
    thread_loop: *mut c_void,
    frame_bytes: usize,
) -> Result<(), String> {
    let mut input = io::stdin().lock();
    let mut frame = vec![0_u8; frame_bytes];
    loop {
        match input.read_exact(&mut frame) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(error) => return Err(format!("the frame pipe failed: {error}")),
        }
        if shared.failed.load(Ordering::Acquire) {
            return Err("the PipeWire stream failed".to_owned());
        }
        // SAFETY: the loop thread runs the stream's callbacks with this lock
        // held, so taking it serializes the frame swap and the trigger.
        unsafe { (shared.library.thread_loop_lock)(thread_loop) };
        std::mem::swap(
            &mut *shared
                .latest
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            &mut frame,
        );
        // SAFETY: the stream is live and the loop lock is held. A stream
        // that is not streaming yet refuses the trigger, which only drops
        // this frame.
        unsafe { (shared.library.stream_trigger_process)(shared.stream) };
        // SAFETY: paired with the lock above.
        unsafe { (shared.library.thread_loop_unlock)(thread_loop) };
    }
}

/// Under unit tests the producer runs as `portal_media::tests::producer_child`
/// of the test executable, told its capture, size and rate here.
#[cfg(test)]
pub const TEST_PRODUCER_ENVIRONMENT: &str = "SEEDDESK_TEST_MEDIA_PRODUCER";

pub fn serve(arguments: &[String]) -> ! {
    let parsed = (|| {
        let [capture, width, height, rate] = arguments else {
            return None;
        };
        Some((
            capture.parse().ok()?,
            width.parse().ok()?,
            height.parse().ok()?,
            rate.parse().ok()?,
        ))
    })();
    let Some((capture, width, height, rate)) = parsed else {
        eprintln!("portal media producer: expected capture, width, height and rate");
        std::process::exit(2);
    };
    match run(capture, width, height, rate) {
        Ok(()) => std::process::exit(0),
        Err(error) => {
            eprintln!("portal media producer: {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The producer helper as the portal's unit tests start it; it does
    /// nothing when run as an ordinary test.
    #[test]
    fn producer_child() {
        let Ok(arguments) = std::env::var(TEST_PRODUCER_ENVIRONMENT) else {
            return;
        };
        let arguments = arguments.split(' ').map(str::to_owned).collect::<Vec<_>>();
        serve(&arguments);
    }

    #[test]
    fn the_offered_format_is_an_exact_spa_object() {
        let pod = enum_format(1280, 800, 30);
        let words = &pod.words;
        assert_eq!(words.len() % 2, 0, "a pod is padded to eight bytes");
        assert_eq!(
            words[0] as usize,
            (words.len() - 2) * 4,
            "the header counts the body"
        );
        assert_eq!(
            &words[1..4],
            &[
                SPA_TYPE_OBJECT,
                SPA_TYPE_OBJECT_FORMAT,
                SPA_PARAM_ENUM_FORMAT
            ]
        );
        // media type: key, flags, Id pod of four bytes padded to eight.
        assert_eq!(
            &words[4..10],
            &[
                SPA_FORMAT_MEDIA_TYPE,
                0,
                4,
                SPA_TYPE_ID,
                SPA_MEDIA_TYPE_VIDEO,
                0
            ]
        );
        // The format choice: an Enum of Ids, default first, then every offer.
        assert_eq!(
            &words[16..27],
            &[
                SPA_FORMAT_VIDEO_FORMAT,
                0,
                36,
                SPA_TYPE_CHOICE,
                SPA_CHOICE_ENUM,
                0,
                4,
                SPA_TYPE_ID,
                SPA_VIDEO_FORMAT_RGBA,
                SPA_VIDEO_FORMAT_RGBA,
                SPA_VIDEO_FORMAT_BGRA
            ]
        );
        assert!(words
            .windows(4)
            .any(|window| window == [8, SPA_TYPE_RECTANGLE, 1280, 800]));
        assert!(words
            .windows(4)
            .any(|window| window == [8, SPA_TYPE_FRACTION, 30, 1]));
        assert_eq!(pod.aligned().len() * 2, words.len());
    }

    #[test]
    fn offered_rgb_colorimetry_is_full_range_srgb() {
        let pod = enum_format(4, 2, 30);
        // Literal upstream keys and enum values pin the ABI independently of
        // the named constants. Every property is an Id, with no choice of a
        // different transfer, YUV matrix or limited RGB range.
        let mut properties = Vec::new();
        let mut at = 4;
        while at < pod.words.len() {
            let value_words = (pod.words[at + 2] as usize).div_ceil(8) * 2;
            properties.push((
                pod.words[at],
                pod.words[at + 2..at + 4 + value_words].to_vec(),
            ));
            at += 4 + value_words;
        }
        for (key, value) in [(0x2000c, 1), (0x2000d, 1), (0x2000e, 7), (0x2000f, 1)] {
            assert_eq!(
                properties.iter().find(|(k, _)| *k == key).unwrap().1,
                [4, SPA_TYPE_ID, value, 0]
            );
        }
    }

    #[test]
    fn a_fixated_format_is_read_back_only_when_it_was_offered() {
        let fixed = |value: Pod| {
            Pod::object(
                SPA_TYPE_OBJECT_FORMAT,
                SPA_PARAM_FORMAT,
                &[
                    (SPA_FORMAT_MEDIA_TYPE, Pod::id(SPA_MEDIA_TYPE_VIDEO)),
                    (SPA_FORMAT_VIDEO_FORMAT, value),
                    (SPA_FORMAT_VIDEO_SIZE, Pod::rectangle(4, 2)),
                ],
            )
            .words
        };
        assert_eq!(
            negotiated_format(&fixed(Pod::id(SPA_VIDEO_FORMAT_BGRX))),
            Some(SPA_VIDEO_FORMAT_BGRX)
        );
        assert_eq!(
            negotiated_format(&fixed(Pod::choice(
                SPA_CHOICE_NONE,
                SPA_TYPE_ID,
                &[SPA_VIDEO_FORMAT_RGBA]
            ))),
            Some(SPA_VIDEO_FORMAT_RGBA)
        );
        // I420 was never offered.
        assert_eq!(negotiated_format(&fixed(Pod::id(2))), None);
        let truncated = fixed(Pod::id(SPA_VIDEO_FORMAT_RGBA));
        assert_eq!(negotiated_format(&truncated[..6]), None);
    }

    #[test]
    fn fixed_choices_retain_old_slots_but_only_the_selected_value_is_active() {
        fn fixed(format: &[u32], colors: Vec<(u32, Pod)>) -> Vec<u32> {
            let mut properties = vec![(
                SPA_FORMAT_VIDEO_FORMAT,
                Pod::choice(SPA_CHOICE_NONE, SPA_TYPE_ID, format),
            )];
            properties.extend(colors);
            Pod::object(SPA_TYPE_OBJECT_FORMAT, SPA_PARAM_FORMAT, &properties).words
        }
        // Real PipeWire/GStreamer negotiation keeps the repeated Enum default
        // in a 24-byte None choice. Fixation may leave other inactive slots too.
        for values in [
            vec![SPA_VIDEO_FORMAT_RGBA, SPA_VIDEO_FORMAT_RGBA],
            OFFERED_FORMATS.to_vec(),
        ] {
            let colors = vec![(
                SPA_FORMAT_VIDEO_TRANSFER_FUNCTION,
                Pod::choice(SPA_CHOICE_NONE, SPA_TYPE_ID, &[SPA_VIDEO_TRANSFER_SRGB, 5]),
            )];
            assert_eq!(
                negotiated_format(&fixed(&values, colors)),
                Some(SPA_VIDEO_FORMAT_RGBA)
            );
        }
        let colors = vec![(
            SPA_FORMAT_VIDEO_TRANSFER_FUNCTION,
            Pod::choice(SPA_CHOICE_NONE, SPA_TYPE_ID, &[5, SPA_VIDEO_TRANSFER_SRGB]),
        )];
        assert_eq!(negotiated_format(&fixed(&OFFERED_FORMATS, colors)), None);
    }

    #[test]
    fn fixation_rejects_contradictory_duplicate_and_malformed_color_fields() {
        let colors = [
            (SPA_FORMAT_VIDEO_COLOR_RANGE, SPA_VIDEO_COLOR_RANGE_0_255),
            (SPA_FORMAT_VIDEO_COLOR_MATRIX, SPA_VIDEO_COLOR_MATRIX_RGB),
            (SPA_FORMAT_VIDEO_TRANSFER_FUNCTION, SPA_VIDEO_TRANSFER_SRGB),
            (
                SPA_FORMAT_VIDEO_COLOR_PRIMARIES,
                SPA_VIDEO_COLOR_PRIMARIES_BT709,
            ),
        ];
        let fixed = |properties: &[(u32, Pod)]| {
            Pod::object(SPA_TYPE_OBJECT_FORMAT, SPA_PARAM_FORMAT, properties).words
        };
        for format in OFFERED_FORMATS {
            let mut properties = vec![(SPA_FORMAT_VIDEO_FORMAT, Pod::id(format))];
            properties.extend(colors.iter().map(|(key, value)| (*key, Pod::id(*value))));
            assert_eq!(negotiated_format(&fixed(&properties)), Some(format));
            properties.reverse();
            assert_eq!(negotiated_format(&fixed(&properties)), Some(format));
            properties.push((SPA_FORMAT_VIDEO_FORMAT, Pod::id(format)));
            assert_eq!(negotiated_format(&fixed(&properties)), None);
        }
        for (key, expected) in colors {
            for value in [
                Pod::id(expected + 1),
                Pod::int(expected),
                Pod::primitive(SPA_TYPE_ID, &[expected, expected]),
                Pod::choice(SPA_CHOICE_ENUM, SPA_TYPE_ID, &[expected, expected]),
                Pod::choice(SPA_CHOICE_NONE, SPA_TYPE_INT, &[expected]),
            ] {
                let properties = [
                    (SPA_FORMAT_VIDEO_FORMAT, Pod::id(SPA_VIDEO_FORMAT_RGBA)),
                    (key, value),
                ];
                assert_eq!(negotiated_format(&fixed(&properties)), None);
            }
            let mut properties = vec![(SPA_FORMAT_VIDEO_FORMAT, Pod::id(SPA_VIDEO_FORMAT_RGBA))];
            properties.push((key, Pod::choice(SPA_CHOICE_NONE, SPA_TYPE_ID, &[expected])));
            assert_eq!(
                negotiated_format(&fixed(&properties)),
                Some(SPA_VIDEO_FORMAT_RGBA)
            );
            properties.push((key, Pod::id(expected)));
            assert_eq!(negotiated_format(&fixed(&properties)), None);
            let mut truncated = fixed(&properties[..2]);
            truncated[0] -= 4;
            assert_eq!(negotiated_format(&truncated), None);
        }
    }

    #[test]
    fn every_buffer_asks_for_a_timestamp_header() {
        assert_eq!(
            header_meta().words,
            [
                56,
                SPA_TYPE_OBJECT,
                SPA_TYPE_OBJECT_PARAM_META,
                SPA_PARAM_META,
                SPA_PARAM_META_TYPE,
                0,
                4,
                SPA_TYPE_ID,
                SPA_META_HEADER,
                0,
                SPA_PARAM_META_SIZE,
                0,
                4,
                SPA_TYPE_INT,
                32,
                0
            ]
        );
    }

    #[test]
    fn frames_are_converted_to_the_negotiated_channel_order() {
        let frame = [1, 2, 3, 4, 5, 6, 7, 8];
        let mut out = [0; 8];
        convert(&frame, SPA_VIDEO_FORMAT_BGRA, &mut out);
        assert_eq!(out, [3, 2, 1, 4, 7, 6, 5, 8]);
        convert(&frame, SPA_VIDEO_FORMAT_RGBX, &mut out);
        assert_eq!(out, frame);
    }
}

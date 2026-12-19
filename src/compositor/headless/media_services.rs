//! The recorder adapter uses this session's clock and a declared build artifact.
//! Broker capture and generation consent scenarios compose through the returned
//! recording's owned input descriptor; this adapter does not supply their pixels.

use super::*;
use seeddesk_test_seal::media::{self, Pulse, RecorderClock, Recording, RecordingSpec};

impl HeadlessSession {
    pub(super) fn start_recording(&self, pulse: &Pulse, spec: RecordingSpec<'_>) -> Recording {
        let record = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-jobs/rust/root-all-features.json");
        let executable = media::recorded_recorder(&record)
            .expect("the headless job's declared root-all-features recorder executable");
        Recording::start(
            pulse,
            &executable,
            RecorderClock {
                path: self.clock.path(),
                consent_started_micros: u64::try_from(
                    crate::clock::behaviour_monotonic().as_micros(),
                )
                .unwrap(),
            },
            spec,
        )
    }
}

/// Independent transfer reference for RGB decoded from the recorder's BT.709
/// video. Matrix/range conversion returns encoded BT.709, not encoded sRGB.
pub(super) fn recorded_color(srgb: [u8; 4]) -> [u8; 4] {
    let mut result = srgb;
    for channel in &mut result[..3] {
        let encoded = f64::from(*channel) / 255.0;
        let linear = if encoded <= 0.04045 {
            encoded / 12.92
        } else {
            ((encoded + 0.055) / 1.055).powf(2.4)
        };
        let video = if linear < 0.018 {
            4.5 * linear
        } else {
            1.099 * linear.powf(0.45) - 0.099
        };
        *channel = (video * 255.0).round() as u8;
    }
    result
}

#[test]
fn the_native_recorder_adapter_transfers_its_only_writer_and_uses_the_session_clock() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 640, 480)]);
    let pulse = Pulse::start();
    let mut recording = session.start_recording(
        &pulse,
        RecordingSpec {
            microphone: false,
            system: false,
            quality: "balanced",
            width: 8,
            height: 8,
            rate: 30,
        },
    );
    recording.connected(&pulse, &[]);
    let color: [u8; 4] = [230, 20, 20, 255];
    let mut producer = File::from(recording.take_capture_writer());
    // One tiny frame fits in the empty pipe while encoder startup is held.
    // The consumer, like the broker, owns the sole writer and its eventual EOF.
    producer.write_all(&color.repeat(8 * 8)).unwrap();
    assert!(!recording.packet_observer_exists());
    session.advance(Duration::from_secs(2));
    drop(producer);
    recording.release_encoder();
    assert_eq!(recording.accepted_frame(), 2_000);
    let saved = recording.finish_and_save(&pulse);
    let decoded = media::media_output(
        session.directory.path(),
        &[
            "-map",
            "0:v:0",
            "-vf",
            "scale=in_color_matrix=bt709:in_range=tv:out_range=pc",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "pipe:1",
        ],
        &saved,
    );
    // The frame accepted at two seconds retains its own interval, after the
    // sixty held intervals from consent to that timestamp.
    assert_eq!(decoded.len(), 8 * 8 * 4 * 61);
    let expected = recorded_color(color);
    assert!(decoded.as_chunks::<4>().0.iter().all(|pixel| {
        pixel[..3]
            .iter()
            .zip(&expected[..3])
            .all(|(actual, expected)| actual.abs_diff(*expected) <= 12)
    }));
    fs::remove_file(saved).unwrap();
    pulse.stop();
}

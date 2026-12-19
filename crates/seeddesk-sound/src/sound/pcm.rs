//! Conversions between [-1.0, 1.0] float mixing and signed 16-bit LE PCM for the sound server, WAV,
//! and AVI audio; routing through `sixteen` ensures every app clips and rounds identically.

/// Converts a float sample to symmetric 16-bit full-scale (so a signal and its inverse are exact
/// opposites), clipping out-of-range values instead of wrapping and mapping NaN to silence.
pub fn sixteen(value: f64) -> i16 {
    if value.is_nan() {
        return 0;
    }
    (value.clamp(-1.0, 1.0) * f64::from(i16::MAX)).round() as i16
}

/// One sixteen-bit sample as the floating-point one an app works with:
/// the reverse of [`sixteen`], reading the most negative sample as exactly
/// minus one.
pub fn from_sixteen(sample: i16) -> f32 {
    f32::from(sample) / 32_768.0
}

pub fn interleaved(frames: &[[f32; 2]]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(frames.len() * 4);
    for [left, right] in frames {
        bytes.extend_from_slice(&sixteen(f64::from(*left)).to_le_bytes());
        bytes.extend_from_slice(&sixteen(f64::from(*right)).to_le_bytes());
    }
    bytes
}

/// Decodes up to `most_frames` of 16-bit LE PCM into stereo: mono duplicates to both sides, >2
/// channels take the first two, `channels` is clamped to 1..=16, and trailing partial-frame bytes
/// are ignored.
pub fn stereo(bytes: &[u8], channels: usize, most_frames: usize) -> Vec<[f32; 2]> {
    let channels = channels.clamp(1, 16);
    let stride = channels * 2;
    bytes
        .chunks_exact(stride)
        .take(most_frames)
        .map(|frame| {
            let sample = |channel: usize| {
                let at = channel * 2;
                from_sixteen(i16::from_le_bytes([frame[at], frame[at + 1]]))
            };
            if channels == 1 {
                let value = sample(0);
                [value, value]
            } else {
                [sample(0), sample(1)]
            }
        })
        .collect()
}

/// Decodes an entire 16-bit recording with no frame budget, matching `stereo` normalization and
/// sharing allocations on clone.
/// # Errors: When `rate` is zero or the decoded representation overflows.
pub fn complete(
    bytes: Vec<u8>,
    channels: usize,
    rate: u32,
) -> Result<super::wav::Complete, super::wav::Error> {
    let format = super::wav::Format::pcm16(channels, rate)?;
    let end = bytes.len();
    let stride = format.stride();
    let incomplete = (!end.is_multiple_of(stride)).then_some(super::wav::Incompleteness {
        declared_frames: (end / stride) as u64,
        present_frames: (end / stride) as u64,
        partial_final_frame: true,
    });
    super::wav::Complete::from_samples(bytes, 0..end, format, incomplete)
}

#[cfg(test)]
mod tests {
    use super::{from_sixteen, interleaved, sixteen, stereo};

    #[test]
    fn complete_native_pcm_retains_all_frames_and_the_same_channel_normalization() {
        for channels in [0, 1, 2, 6, 20] {
            let bytes: Vec<_> = [8192_i16, -8192, 4096, -4096]
                .iter()
                .cycle()
                .take(channels.clamp(1, 16) * 3)
                .flat_map(|v| v.to_le_bytes())
                .collect();
            let expected = stereo(&bytes, channels, usize::MAX);
            let complete = super::complete(bytes, channels, 96_000).unwrap();
            assert_eq!(complete.rate(), 96_000);
            assert_eq!(complete.len(), 3);
            assert_eq!(complete.iter().collect::<Vec<_>>(), expected);
            assert_eq!(complete.frame(3), [0.0; 2]);
            assert_eq!(complete, complete.clone());
        }
        let partial = super::complete(vec![0; 5], 2, 48_000).unwrap();
        assert_eq!(partial.len(), 1);
        assert!(partial.incomplete().unwrap().partial_final_frame);
    }

    #[test]
    fn full_scale_is_the_loudest_sample_and_louder_is_clipped() {
        assert_eq!(sixteen(1.0), i16::MAX);
        assert_eq!(sixteen(-1.0), -i16::MAX, "an inverse is an exact opposite");
        assert_eq!(sixteen(9.0), i16::MAX, "and anything louder is clipped");
        assert_eq!(sixteen(-9.0), -i16::MAX);
        assert_eq!(sixteen(f64::INFINITY), i16::MAX);
        assert_eq!(sixteen(0.0), 0);
        assert_eq!(sixteen(f64::NAN), 0, "what is not a number is silence");
        assert_eq!(sixteen(0.5), 16_384, "and the rest is rounded");
    }

    #[test]
    fn a_sample_read_back_is_the_one_written() {
        for value in [-1.0_f32, -0.5, -0.001, 0.0, 0.25, 0.999] {
            let back = from_sixteen(sixteen(f64::from(value)));
            assert!((back - value).abs() < 0.0001, "{value} came back {back}");
        }
        assert_eq!(from_sixteen(i16::MIN), -1.0);
    }

    #[test]
    fn stereo_frames_go_out_left_first_and_come_back_the_same() {
        let frames = [[0.5, -0.5], [0.25, 0.0]];
        let bytes = interleaved(&frames);
        assert_eq!(bytes.len(), 8);
        assert_eq!(&bytes[..2], &16_384_i16.to_le_bytes());
        assert_eq!(&bytes[2..4], &(-16_384_i16).to_le_bytes());
        let read = stereo(&bytes, 2, usize::MAX);
        assert_eq!(read.len(), 2);
        for (written, read) in frames.iter().zip(&read) {
            assert!((written[0] - read[0]).abs() < 0.001);
            assert!((written[1] - read[1]).abs() < 0.001);
        }
    }

    #[test]
    fn one_channel_is_heard_from_both_sides_and_more_are_taken_as_two() {
        let mono = stereo(&8_192_i16.to_le_bytes().repeat(3), 1, usize::MAX);
        assert_eq!(mono.len(), 3);
        assert_eq!(mono[0][0], mono[0][1]);
        let mut surround = Vec::new();
        for sample in [100_i16, -100, 7, 7, 7, 7] {
            surround.extend_from_slice(&sample.to_le_bytes());
        }
        let taken = stereo(&surround, 6, usize::MAX);
        assert_eq!(taken.len(), 1);
        assert!(taken[0][0] > 0.0 && taken[0][1] < 0.0);
        assert_eq!(stereo(&[0, 0, 0], 2, usize::MAX).len(), 0);
        assert_eq!(stereo(&[0; 400], 2, 10).len(), 10);
        assert_eq!(stereo(&[0; 8], 0, usize::MAX).len(), 4, "held to one");
    }
}

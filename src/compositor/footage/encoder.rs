//! The video file: every recorded frame, exactly as composed, handed to the
//! host's `ffmpeg` (a declared test-environment package) over a pipe and kept
//! losslessly as FFV1 in Matroska, which any ffmpeg-based importer reads.

use anyhow::{ensure, Context, Result};
use seeddesk_test_seal::process::{OwnedProcess, ProcessSpec};
use std::io::Write;
use std::os::fd::OwnedFd;
use std::path::Path;

pub(super) const VIDEO_FILE: &str = "footage.mkv";

pub(super) struct Encoder {
    process: OwnedProcess,
    pipe: Option<std::io::PipeWriter>,
    frame_bytes: usize,
}

impl Encoder {
    /// `rate_millihertz` frames a second, each `width` by `height` RGBA.
    pub(super) fn start(
        directory: &Path,
        width: u32,
        height: u32,
        rate_millihertz: u32,
    ) -> Result<Self> {
        let (reader, writer) = std::io::pipe().context("open the encoder's pipe")?;
        let spec = ProcessSpec::new("/usr/bin/ffmpeg", directory)
            .stdin(OwnedFd::from(reader))
            .args_from([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "-video_size",
                &format!("{width}x{height}"),
                "-framerate",
                &format!("{rate_millihertz}/1000"),
                "-i",
                "pipe:0",
                "-an",
                // Every frame stands alone and carries its own checksums, so
                // an editor seeks to any frame and a damaged file says where.
                "-c:v",
                "ffv1",
                "-level",
                "3",
                "-g",
                "1",
                "-slices",
                "4",
                "-slicecrc",
                "1",
                "-pix_fmt",
                "bgr0",
                // No encoder version or creation time in the file: one
                // recording of one script is the same bytes every time.
                "-fflags",
                "+bitexact",
                "-flags:v",
                "+bitexact",
                "-map_metadata",
                "-1",
                "-y",
                VIDEO_FILE,
            ]);
        let mut process = OwnedProcess::spawn_held(spec).context("start ffmpeg")?;
        process.release().context("release ffmpeg")?;
        Ok(Self {
            process,
            pipe: Some(writer),
            frame_bytes: width as usize * height as usize * 4,
        })
    }

    pub(super) fn write(&mut self, pixels: &[u8]) -> Result<()> {
        ensure!(
            pixels.len() == self.frame_bytes,
            "a frame of {} bytes is not the recording's size",
            pixels.len()
        );
        self.pipe
            .as_mut()
            .expect("an open recording")
            .write_all(pixels)
            .context("hand ffmpeg a frame (it may have stopped: see its error above)")
    }

    pub(super) fn finish(mut self) -> Result<()> {
        drop(self.pipe.take());
        let state = self.process.finish().context("wait for ffmpeg")?;
        ensure!(
            state.exit_code == Some(0),
            "ffmpeg failed to write the video: {state:?}"
        );
        Ok(())
    }
}

trait Arguments {
    fn args_from<'a>(self, arguments: impl IntoIterator<Item = &'a str>) -> Self;
}

impl Arguments for ProcessSpec {
    fn args_from<'a>(self, arguments: impl IntoIterator<Item = &'a str>) -> Self {
        arguments.into_iter().fold(self, ProcessSpec::arg)
    }
}

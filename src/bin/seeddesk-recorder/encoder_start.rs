//! A GPU encoder's start, which the recording survives.
//!
//! A GPU encoder passed its probe moments before the recording, but its
//! device can still refuse the recording itself: another program took the
//! last encoding session, or the GPU was reset. Until the encoder has written
//! any output, the stream keeps its header and first frame. If the encoder's
//! input closes before then, the recording continues on the software encoder:
//! it receives that header and first frame again, then the stream from the
//! next whole frame on. The frames between them are lost; the first frame is
//! held until the next one arrives, as for any frame the broker could not
//! deliver, so the recording keeps its timeline. Once the encoder has written
//! output, its start is behind it and nothing more is kept.

use super::monotonic_video::Layout;
use std::io::{self, Write};

/// The encoder input a [`super::monotonic_video::VideoStream`] writes to.
pub(super) struct StartingEncoder<W, S, R> {
    sink: W,
    /// Whether the encoder has written output yet, and how to retire it and
    /// start the fallback: present until either has happened.
    fallback: Option<(S, R)>,
    layout: Layout,
    /// The stream's first bytes, up to the end of its first frame, while
    /// `fallback` stands.
    retained: Vec<u8>,
    /// Stream bytes accepted from the writer.
    position: u64,
    /// The next frame boundary at which to ask whether the encoder started.
    next_check: u64,
    /// The end of a frame the replacement never receives, after a restart
    /// in its middle.
    skip_to: u64,
}

impl<W, S, R> StartingEncoder<W, S, R>
where
    W: Write,
    S: FnMut() -> bool,
    R: FnOnce() -> io::Result<W>,
{
    /// `started` answers whether the encoder behind `sink` has written
    /// output. `restart` retires that encoder and answers the input of the
    /// fallback, or refuses. Without a fallback the input is `sink` alone.
    pub(super) fn new(sink: W, layout: Layout, fallback: Option<(S, R)>) -> Self {
        let first = layout.header + layout.frame;
        Self {
            sink,
            fallback,
            layout,
            retained: Vec::new(),
            position: 0,
            next_check: first,
            skip_to: 0,
        }
    }

    fn accepted(&mut self, bytes: &[u8]) {
        let Some((started, _)) = self.fallback.as_mut() else {
            self.position += bytes.len() as u64;
            return;
        };
        let first = self.layout.header + self.layout.frame;
        if self.position < first {
            let kept = bytes
                .len()
                .min(usize::try_from(first - self.position).unwrap_or(usize::MAX));
            self.retained.extend_from_slice(&bytes[..kept]);
        }
        self.position += bytes.len() as u64;
        if self.position >= self.next_check {
            if started() {
                self.fallback = None;
                self.retained = Vec::new();
            } else {
                while self.next_check <= self.position {
                    self.next_check += self.layout.frame;
                }
            }
        }
    }

    /// Hands the stream to the fallback. Its input receives the kept
    /// header and first frame; a frame begun but not finished is skipped.
    fn restart(&mut self) -> io::Result<()> {
        let (_, restart) = self
            .fallback
            .take()
            .expect("a restart has a fallback to start");
        self.sink = restart()?;
        self.sink.write_all(&self.retained)?;
        self.retained = Vec::new();
        let first = self.layout.header + self.layout.frame;
        if self.position > first {
            let into_frame = (self.position - first) % self.layout.frame;
            if into_frame != 0 {
                self.skip_to = self.position + self.layout.frame - into_frame;
            }
        }
        Ok(())
    }
}

impl<W, S, R> Write for StartingEncoder<W, S, R>
where
    W: Write,
    S: FnMut() -> bool,
    R: FnOnce() -> io::Result<W>,
{
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        if input.is_empty() {
            return Ok(0);
        }
        if self.position < self.skip_to {
            let skipped = input
                .len()
                .min(usize::try_from(self.skip_to - self.position).unwrap_or(usize::MAX));
            self.position += skipped as u64;
            return Ok(skipped);
        }
        match self.sink.write(input) {
            Ok(written) => {
                self.accepted(&input[..written]);
                Ok(written)
            }
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe && self.fallback.is_some() => {
                self.restart()?;
                self.write(input)
            }
            Err(error) => Err(error),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.sink.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};

    /// An encoder input that accepts `capacity` bytes and then reports its
    /// reader gone, as a pipe does once its encoder has exited.
    #[derive(Clone, Default)]
    struct Input {
        received: Rc<RefCell<Vec<u8>>>,
        capacity: Option<usize>,
    }

    impl Write for Input {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let mut received = self.received.borrow_mut();
            let room = self.capacity.map_or(bytes.len(), |capacity| {
                capacity.saturating_sub(received.len())
            });
            if room == 0 {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            // Short writes, as a pipe makes, cross every boundary unevenly.
            let count = bytes.len().min(room).min(7);
            received.extend_from_slice(&bytes[..count]);
            Ok(count)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    const LAYOUT: Layout = Layout {
        header: 10,
        frame: 6,
    };

    fn stream(frames: u8) -> Vec<u8> {
        let mut bytes = vec![0; 10];
        for frame in 1..=frames {
            bytes.extend([frame; 6]);
        }
        bytes
    }

    fn write(
        first: Input,
        fallback: Input,
        started_after: Option<usize>,
        frames: u8,
    ) -> (io::Result<()>, usize) {
        let restarts = Rc::new(RefCell::new(0));
        let checks = RefCell::new(0);
        let counted = Rc::clone(&restarts);
        let started = || {
            *checks.borrow_mut() += 1;
            started_after.is_some_and(|after| *checks.borrow() > after)
        };
        let restart = move || {
            *counted.borrow_mut() += 1;
            Ok(fallback)
        };
        let mut encoder = StartingEncoder::new(first, LAYOUT, Some((started, restart)));
        let result = encoder.write_all(&stream(frames));
        drop(encoder);
        let restarts = *restarts.borrow();
        (result, restarts)
    }

    #[test]
    fn an_encoder_that_ends_mid_frame_hands_over_its_first_frame_and_the_next_whole_one() {
        let fallback = Input::default();
        // The first encoder takes the header, the first frame, the second and
        // half the third before its input closes.
        let first = Input {
            capacity: Some(10 + 6 + 6 + 3),
            ..Input::default()
        };
        let (result, restarts) = write(first, fallback.clone(), None, 5);
        result.unwrap();
        assert_eq!(restarts, 1);
        let expected = [stream(1), vec![4; 6], vec![5; 6]].concat();
        assert_eq!(*fallback.received.borrow(), expected);
    }

    #[test]
    fn an_encoder_that_ends_on_a_frame_boundary_or_in_its_first_frame_loses_nothing_more() {
        for (capacity, expected) in [
            (16, [stream(1), vec![2; 6], vec![3; 6]].concat()),
            (4, stream(3)),
            (13, stream(3)),
            (0, stream(3)),
        ] {
            let fallback = Input::default();
            let first = Input {
                capacity: Some(capacity),
                ..Input::default()
            };
            let (result, restarts) = write(first, fallback.clone(), None, 3);
            result.unwrap();
            assert_eq!(restarts, 1, "capacity {capacity}");
            assert_eq!(*fallback.received.borrow(), expected, "capacity {capacity}");
        }
    }

    #[test]
    fn an_encoder_that_started_keeps_its_failure_and_nothing_is_kept_for_it() {
        let fallback = Input::default();
        let first = Input {
            capacity: Some(10 + 6 * 3),
            ..Input::default()
        };
        // It wrote output by the end of the second frame.
        let (result, restarts) = write(first.clone(), fallback.clone(), Some(1), 5);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(restarts, 0);
        assert!(fallback.received.borrow().is_empty());
        assert_eq!(*first.received.borrow(), stream(3));
    }

    #[test]
    fn only_one_restart_is_made_and_a_refused_restart_is_the_streams_failure() {
        let fallback = Input {
            capacity: Some(10 + 6 + 2),
            ..Input::default()
        };
        let first = Input {
            capacity: Some(12),
            ..Input::default()
        };
        let (result, restarts) = write(first, fallback, None, 4);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(restarts, 1);

        let started = || false;
        let restart = || Err::<Input, _>(io::Error::other("the failed encoder wrote output"));
        let mut encoder = StartingEncoder::new(
            Input {
                capacity: Some(3),
                ..Input::default()
            },
            LAYOUT,
            Some((started, restart)),
        );
        let error = encoder.write_all(&stream(2)).unwrap_err();
        assert_eq!(error.to_string(), "the failed encoder wrote output");
    }

    #[test]
    fn without_a_fallback_the_input_passes_through_and_keeps_its_failure() {
        let first = Input {
            capacity: Some(20),
            ..Input::default()
        };
        let mut encoder = StartingEncoder::new(
            first.clone(),
            LAYOUT,
            None::<(fn() -> bool, fn() -> io::Result<Input>)>,
        );
        assert_eq!(
            encoder.write_all(&stream(3)).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(*first.received.borrow(), stream(3)[..20]);
        assert!(encoder.retained.is_empty());
    }

    #[test]
    fn the_layout_is_the_streams_own() {
        use super::super::monotonic_video::VideoStream;
        use std::time::Duration;
        let (width, height, rate) = (5, 3, 24);
        let layout = Layout::of(width, height, rate);
        let mut bytes = Vec::new();
        let mut moments = [0, 41, 83].into_iter();
        {
            let mut stream = VideoStream::new(&mut bytes, width, height, rate, || {
                Duration::from_millis(moments.next().unwrap())
            })
            .unwrap();
            for _ in 0..3 {
                stream.write_all(&[9; 5 * 3 * 4]).unwrap();
            }
        }
        assert_eq!(bytes.len() as u64, layout.header + 3 * layout.frame);
        // Each frame begins with a cluster's identifier.
        for frame in 0..3 {
            let start = (layout.header + frame * layout.frame) as usize;
            assert_eq!(bytes[start..start + 4], [0x1f, 0x43, 0xb6, 0x75]);
        }
    }
}

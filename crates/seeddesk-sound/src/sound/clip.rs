//! Plays a sound on a dedicated thread without blocking the UI; stopping or dropping the `Clip`
//! closes the underlying socket directly so blocking server waits wake immediately and the server
//! aborts the stream.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::connection::Closer;
use super::playback::Playback;
use super::player::Setup;

pub struct Clip {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    stopped: AtomicBool,
    /// The thread has nothing more to do: the sound was heard, stopped, or
    /// could not be played.
    finished: AtomicBool,
    closer: Mutex<Option<Closer>>,
    failure: Mutex<Option<io::Error>>,
}

impl Clip {
    /// Plays frame-aligned `sound` `times` times on a background thread (`setup.listen` can be long
    /// because stopping closes the socket directly). Errors only if thread spawn fails;
    /// connection/playback errors go to `Clip::take_failure`.
    pub fn play(setup: Setup, sound: Arc<[u8]>, times: usize) -> io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let thread = Arc::clone(&shared);
        std::thread::Builder::new()
            .name(format!("{}-sound", setup.name))
            .spawn(move || run(&setup, &sound, times, &thread))?;
        Ok(Self { shared })
    }

    /// Whether the sound is still playing, or still on its way to the server.
    #[must_use]
    pub fn is_playing(&self) -> bool {
        !self.shared.finished.load(Ordering::SeqCst)
    }

    /// Why the sound could not be played, once: taken so that a window says it
    /// once rather than every time it looks.
    #[must_use]
    pub fn take_failure(&self) -> Option<io::Error> {
        self.shared
            .failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    pub fn stop(&self) {
        // The flag first and the connection after, while the thread stores
        // the connection first and reads the flag after: whichever of the two
        // comes second sees what the other did.
        self.shared.stopped.store(true, Ordering::SeqCst);
        if let Some(closer) = self
            .shared
            .closer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            closer.close();
        }
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        self.stop();
    }
}

impl std::fmt::Debug for Clip {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Clip")
            .field("playing", &self.is_playing())
            .finish_non_exhaustive()
    }
}

fn run(setup: &Setup, sound: &[u8], times: usize, shared: &Shared) {
    let outcome = (|| {
        let mut stream = Playback::open(&setup.socket, &setup.client, &setup.stream)?;
        *shared.closer.lock().unwrap_or_else(PoisonError::into_inner) = Some(stream.closer()?);
        if shared.stopped.load(Ordering::SeqCst) {
            return Ok(());
        }
        stream.set_wait(setup.listen)?;
        let whole = sound.len() - sound.len() % setup.stream.frame_bytes();
        feed(&mut stream, &sound[..whole], times)?;
        stream.drain()
    })();
    if let Err(error) = outcome {
        // A connection the window ended is the quiet it asked for, not a
        // failure to say.
        if !shared.stopped.load(Ordering::SeqCst) {
            *shared
                .failure
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(error);
        }
    }
    shared.finished.store(true, Ordering::SeqCst);
}

fn feed(stream: &mut Playback, sound: &[u8], times: usize) -> io::Result<()> {
    let total = sound.len().saturating_mul(times);
    let mut written = 0usize;
    let mut frames = Vec::new();
    while written < total {
        let mut wanted = stream.wanted().min(total - written);
        if wanted == 0 {
            stream.listen()?;
            continue;
        }
        frames.clear();
        while wanted > 0 {
            let at = written % sound.len();
            let taking = (sound.len() - at).min(wanted);
            frames.extend_from_slice(&sound[at..at + taking]);
            written += taking;
            wanted -= taking;
        }
        stream.write(&frames)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::feed;
    use crate::sound::connection::tests::written;
    use crate::sound::playback::tests::{request, stream, MUSIC};
    use std::net::Shutdown;

    #[test]
    fn a_sound_is_played_the_times_it_was_asked_and_not_a_frame_more() {
        let sound: Vec<u8> = (0..12u8).collect();
        let (mut playback, mut server) = stream(&MUSIC, 8);
        request(&mut server, 16);
        request(&mut server, 400);
        feed(&mut playback, &sound, 3).expect("the whole sound");
        let played: Vec<u8> = written(&mut server)
            .into_iter()
            .filter(|(command, _, _)| *command == u32::MAX)
            .flat_map(|(_, _, frames)| frames)
            .collect();
        assert_eq!(played, [sound.clone(), sound.clone(), sound].concat());
        assert_eq!(
            playback.wanted(),
            8 + 16 + 400 - 36,
            "what the server asked for beyond the sound is left unsent"
        );
    }

    #[test]
    fn a_server_that_goes_away_mid_sound_ends_the_clip_with_its_reason() {
        let sound = vec![0u8; 4_000];
        let (mut playback, server) = stream(&MUSIC, 1_000);
        server
            .shutdown(Shutdown::Write)
            .expect("the server goes away");
        assert!(feed(&mut playback, &sound, 1).is_err());
    }

    #[test]
    fn nothing_to_play_is_played_at_once() {
        let (mut playback, _server) = stream(&MUSIC, 0);
        feed(&mut playback, &[0u8; 4], 0).expect("no times over is nothing");
    }
}

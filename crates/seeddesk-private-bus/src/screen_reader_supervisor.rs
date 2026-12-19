//! The screen reader's supervisor: the host's Orca, for as long as the
//! desktop wants it.
//!
//! The desktop launches this through the session-bus holder, so Orca runs on
//! the private session bus every application gets, finds the accessibility
//! bus through the desktop's discovery relay, and starts its own speech. The
//! supervisor keeps one standing watch on the active desktop: `run: false`,
//! or a desktop that answered the watch at all, stops Orca and ends the
//! supervisor; a desktop being replaced closes nothing, because the broker
//! keeps the watch's socket across a reload. When Orca ends by itself, a
//! clean exit is the person quitting it, which the desktop is told so the
//! choice they made stands; anything else ends the supervisor, and the
//! desktop starts a new one a few seconds later.

use std::{
    io,
    os::unix::process::ExitStatusExt,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};

use anyhow::{Context, Result};
use seeddesk_core::desktop_service;

pub const ARGUMENT: &str = "--seeddesk-screen-reader";
/// Where both supported distributions install Orca.
const ORCA: &str = "/usr/bin/orca";
const SERVICE: &str = "screen_reader";
const VERSION: u32 = 1;
/// How long Orca is given to finish speaking and leave after being asked.
const LEAVE: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(100);
const REPORT: Duration = Duration::from_secs(5);

enum Heard {
    Stop,
    Lost,
}

pub fn run() -> Result<()> {
    // SAFETY: getuid always succeeds.
    let uid = unsafe { libc::getuid() };
    let socket = desktop_service::socket_path(uid);
    let mut orca = Command::new(ORCA)
        .stdin(Stdio::null())
        .spawn()
        .with_context(|| format!("start the screen reader at {ORCA}"))?;
    let (heard, hearing) = mpsc::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let watching = {
        let cancelled = cancelled.clone();
        let socket = socket.clone();
        std::thread::spawn(move || watch(&socket, &cancelled, &heard))
    };
    let outcome = loop {
        if let Some(status) = orca.try_wait()? {
            break if status.success() {
                // The person quit the reader through its own command.
                let _ = report_ended(&socket);
                Ok(())
            } else {
                Err(anyhow::anyhow!(
                    "the screen reader ended with {}",
                    status.code().map_or_else(
                        || format!("signal {:?}", status.signal()),
                        |code| format!("status {code}")
                    )
                ))
            };
        }
        match hearing.recv_timeout(POLL) {
            Ok(Heard::Stop) | Ok(Heard::Lost) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                leave(&mut orca);
                break Ok(());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    };
    cancelled.store(true, Ordering::Release);
    let _ = watching.join();
    outcome
}

fn watch(socket: &Path, cancelled: &AtomicBool, heard: &mpsc::Sender<Heard>) {
    let body = serde_json::json!({"service": SERVICE, "version": VERSION, "operation": "watch"});
    let Ok(body) = serde_json::to_vec(&body) else {
        let _ = heard.send(Heard::Lost);
        return;
    };
    let ended = desktop_service::watch(socket, &body, None, cancelled, |message| {
        let run = serde_json::from_slice::<serde_json::Value>(&message)
            .ok()
            .and_then(|message| message.get("run").and_then(serde_json::Value::as_bool));
        if run == Some(true) {
            Ok(())
        } else {
            let _ = heard.send(Heard::Stop);
            anyhow::bail!("the desktop asked the screen reader to stop")
        }
    });
    if !cancelled.load(Ordering::Acquire) {
        let _ = heard.send(if ended.is_ok() {
            Heard::Stop
        } else {
            Heard::Lost
        });
    }
}

fn leave(orca: &mut Child) {
    // SAFETY: the child is this process's own, not yet reaped.
    unsafe {
        libc::kill(orca.id() as libc::pid_t, libc::SIGTERM);
    }
    let until = seeddesk_core::clock::behaviour() + LEAVE;
    while seeddesk_core::clock::behaviour() < until {
        if matches!(orca.try_wait(), Ok(Some(_))) {
            return;
        }
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt Orca is given a moment to finish speaking; only its
        // exit or the end of that moment ends the wait
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(POLL));
    }
    let _ = orca.kill();
    let _ = orca.wait();
}

fn report_ended(socket: &Path) -> io::Result<()> {
    let body = serde_json::json!({"service": SERVICE, "version": VERSION, "operation": "ended"});
    desktop_service::call(
        socket,
        &serde_json::to_vec(&body).map_err(io::Error::other)?,
        None,
        None,
        REPORT,
    )
    .map(|_| ())
    .map_err(|error| io::Error::other(format!("{error:#}")))
}

//! Registering a security key: `pamu2fcfg` waits for the key to be touched
//! and prints the new credential, which Settings then puts on the account's
//! line itself.
//!
//! `pamu2fcfg` registers the first authenticator it lists, so the program
//! runs only while no security key is plugged in: the person plugs the key
//! in after pressing Register, and `pamu2fcfg` waits for it. Settings counts
//! again once the program returned and keeps the credential only while at
//! most one key is plugged in (`authenticators`).
//!
//! The program runs on a worker, with nothing to read, for at most
//! [`PATIENCE`] and [`MAXIMUM_OUTPUT`] bytes. A cancellation, or the page
//! closing, stops it within a tenth of a second.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use seeddesk_wait::{self as wait, Bounded, Output};

use super::authenticators::{self, Seen};

/// pam-u2f's registration tool, where distributions install it.
pub const PROGRAM: &str = "/usr/bin/pamu2fcfg";

/// How long a key may take to be touched.
pub const PATIENCE: Duration = Duration::from_secs(60);

/// The most `pamu2fcfg` may print. One credential is a few hundred bytes.
pub const MAXIMUM_OUTPUT: usize = 16 * 1024;

/// The most of what `pamu2fcfg` says went wrong that is kept, and of that, shown.
const MAXIMUM_COMPLAINT: u64 = 4 * 1024;
const SHOWN_COMPLAINT: usize = 300;

/// How often a running registration looks whether it was cancelled.
const LOOK: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The new key's credential, without the colon `pamu2fcfg` puts first.
    Credential(String),
    Missing,
    /// With what `pamu2fcfg` said about it, or nothing.
    Failed(String),
    TimedOut,
    Cancelled,
    /// `pamu2fcfg` printed something other than one credential.
    Unexpected,
    /// Security keys Settings saw plugged in, so it registered nothing.
    Attached(usize),
    /// A plugged-in device whose description Settings cannot read, so it
    /// cannot tell whether that is a security key, and registered nothing.
    Unchecked,
}

/// The credential in what `pamu2fcfg -n` printed: one line, a colon, then
/// the key handle and the rest of the credential after a comma, written in
/// the characters base64 and the credential's separators use.
pub fn credential(output: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(output).ok()?;
    let line = text.strip_suffix('\n').unwrap_or(text);
    let credential = line.strip_prefix(':')?;
    let (handle, rest) = credential.split_once(',')?;
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | ',' | '-');
    (!handle.is_empty() && !rest.is_empty() && credential.chars().all(allowed))
        .then(|| credential.to_owned())
}

/// Where `pamu2fcfg` writes what goes wrong: memory that cannot grow, so a program that never stops
/// complaining fills nothing, and whose end never has to be waited for.
fn complaints() -> io::Result<File> {
    use rustix::fs::{fcntl_add_seals, memfd_create, MemfdFlags, SealFlags};
    let memory = memfd_create(
        c"settings-security-key",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?;
    let file = File::from(memory);
    file.set_len(MAXIMUM_COMPLAINT)?;
    fcntl_add_seals(&file, SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL)?;
    Ok(file)
}

/// The end of what was written to `complaints`, as one line of readable text.
fn complaint(complaints: &File) -> String {
    let mut bytes = vec![0; MAXIMUM_COMPLAINT as usize];
    let read = complaints.read_at(&mut bytes, 0).unwrap_or(0);
    // What was never written reads as zeros.
    let written = bytes[..read].split(|byte| *byte == 0).next().unwrap_or(&[]);
    let text = String::from_utf8_lossy(written);
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect();
    let line = words.join(" ");
    let over = line.chars().count().saturating_sub(SHOWN_COMPLAINT);
    if over == 0 {
        return line;
    }
    format!("…{}", line.chars().skip(over).collect::<String>())
}

/// Run `program -n` until it prints a credential, fails, runs out of
/// patience or `cancelled` is raised, with the machine's own security keys.
/// Call on a worker only.
pub fn ask(program: &Path, cancelled: &AtomicBool) -> Answer {
    ask_among(
        program,
        Path::new(authenticators::CLASS),
        cancelled,
        Some(PATIENCE),
    )
}

/// [`ask`], counting the security keys listed in `class`. Without
/// `patience` the program runs until it ends or `cancelled` is raised.
pub(super) fn ask_among(
    program: &Path,
    class: &Path,
    cancelled: &AtomicBool,
    patience: Option<Duration>,
) -> Answer {
    // The key to register is plugged in only after this look.
    match authenticators::attached(class) {
        Ok(Seen::Authenticators(0)) => {}
        Ok(Seen::Authenticators(count)) => return Answer::Attached(count),
        Ok(Seen::Unknown) => return Answer::Unchecked,
        Err(_) => return Answer::Failed(String::new()),
    }
    // Without a place for its complaints the program still registers a key.
    let said = complaints().ok();
    let stderr = said
        .as_ref()
        .and_then(|said| said.try_clone().ok())
        .map_or_else(Stdio::null, Stdio::from);
    let failed = || Answer::Failed(said.as_ref().map(complaint).unwrap_or_default());
    let mut command = Command::new(program);
    // `-n` leaves the user name out: Settings puts the key on the account's
    // own line.
    command.arg("-n").stdin(Stdio::null()).stderr(stderr);
    let deadline = patience.map(|patience| Instant::now() + patience);
    let bound = || {
        if cancelled.load(Ordering::Acquire) {
            return None;
        }
        let Some(deadline) = deadline else {
            return Some(LOOK);
        };
        deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .map(|left| left.min(LOOK))
    };
    let answer = wait::bounded_output(&mut command, Output::Stdout, MAXIMUM_OUTPUT, &bound);
    if cancelled.load(Ordering::Acquire) {
        return Answer::Cancelled;
    }
    match answer {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Answer::Missing,
        Err(_) => failed(),
        Ok(Bounded::TimedOut) => Answer::TimedOut,
        Ok(Bounded::TooLong) => Answer::Unexpected,
        Ok(Bounded::Finished { status, output }) if status.success() => match credential(&output) {
            None => Answer::Unexpected,
            Some(credential) => registered(class, credential),
        },
        Ok(Bounded::Finished { .. }) => failed(),
    }
}

/// The credential `pamu2fcfg` returned, kept only while at most one security
/// key is plugged in: with two, either may be the one it registered. None
/// counts too, since the person may unplug the key the moment it was touched.
fn registered(class: &Path, credential: String) -> Answer {
    match authenticators::attached(class) {
        Ok(Seen::Authenticators(count)) if count >= 2 => Answer::Attached(count),
        Ok(Seen::Authenticators(_)) => Answer::Credential(credential),
        Ok(Seen::Unknown) => Answer::Unchecked,
        Err(_) => Answer::Failed(String::new()),
    }
}

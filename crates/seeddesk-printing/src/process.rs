use crate::{valid_address, valid_name, Error, Options, Printer};
use std::{
    fs::File,
    io::Read,
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

/// Fixed executable and argv only; bounded output, runtime, and descendant cleanup.
pub fn run_bounded(command: &mut Command, timeout: Duration) -> Result<Vec<u8>, Error> {
    run(command, timeout, false, false).map_err(RunFailure::error)
}
#[derive(Debug)]
pub(crate) enum RunFailure {
    NotStarted,
    Started(Error),
}
impl RunFailure {
    fn error(self) -> Error {
        match self {
            Self::NotStarted => Error::Unavailable,
            Self::Started(error) => error,
        }
    }
}
impl From<Error> for RunFailure {
    fn from(error: Error) -> Self {
        Self::Started(error)
    }
}
pub(crate) fn run_authorized(
    command: &mut Command,
    timeout: Duration,
) -> Result<Vec<u8>, RunFailure> {
    run(command, timeout, false, true)
}
fn run(
    command: &mut Command,
    timeout: Duration,
    no_matches_ok: bool,
    authorization: bool,
) -> Result<Vec<u8>, RunFailure> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|_| RunFailure::NotStarted)?;
    let stdout = child.stdout.take().ok_or(Error::Unavailable)?;
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(128 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let deadline = Instant::now() + timeout;
    let remaining = || {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
    };
    let result = match seeddesk_wait::child_exit(&mut child, &remaining) {
        Ok(Some(status)) if status.success() || (no_matches_ok && status.code() == Some(1)) => {
            Ok(())
        }
        Ok(Some(status)) if authorization && matches!(status.code(), Some(126 | 127)) => {
            Err(Error::Unauthorized)
        }
        Ok(Some(_)) => Err(Error::Refused),
        Ok(None) | Err(_) => Err(Error::Uncertain),
    };
    // SAFETY: this child created its own process group; no other app is targeted.
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.wait();
    let output = reader
        .join()
        .map_err(|_| Error::Unavailable)?
        .map_err(|_| Error::Unavailable)?;
    result?;
    if output.len() > 128 * 1024 {
        return Err(Error::Unavailable.into());
    }
    Ok(output)
}

/// Query advertised driverless printers for both address and display name (avoiding bare
/// hostnames); uses a longer search window than ordinary mDNS lookups so sleeping printers can
/// reply.
pub(crate) fn advertised_printers() -> Result<Vec<crate::Device>, Error> {
    let output = run(
        Command::new("/usr/bin/ippfind").args([
            "-T",
            &crate::DEVICE_SEARCH.as_secs().to_string(),
            "_ipp._tcp",
            "_ipps._tcp",
            "-x",
            "/bin/echo",
            "{}",
            "{service_name}",
            ";",
        ]),
        Duration::from_secs(9),
        true,
        false,
    )
    .map_err(RunFailure::error)?;
    let text = std::str::from_utf8(&output).map_err(|_| Error::Unavailable)?;
    Ok(text
        .lines()
        .filter_map(|line| {
            let (address, name) = line.split_once(' ').unwrap_or((line, ""));
            valid_address(address).then(|| crate::Device {
                model: crate::device_label(name),
                address: address.to_owned(),
            })
        })
        .take(crate::MAX_PRINTERS)
        .collect())
}

pub fn set_preferences(
    printer: &Printer,
    options: &Options,
    make_default: bool,
) -> Result<(), Error> {
    if !printer.supports(options) {
        return Err(Error::Unsupported);
    }
    let mut command = Command::new("/usr/bin/lpoptions");
    command.args([if make_default { "-d" } else { "-p" }, &printer.name]);
    for (key, value) in [
        ("media", options.media.clone()),
        ("sides", options.sides.clone()),
        ("print-color-mode", options.color.clone()),
        ("copies", options.copies.to_string()),
    ] {
        if !value.is_empty() {
            command.arg("-o").arg(format!("{key}={value}"));
        }
    }
    run_bounded(&mut command, Duration::from_secs(8)).map(|_| ())
}

fn preferences() -> Vec<String> {
    let Some(home) = std::env::var_os("HOME") else {
        return vec![];
    };
    let Ok(file) = File::open(PathBuf::from(home).join(".cups/lpoptions")) else {
        return vec![];
    };
    let mut text = String::new();
    if file.take(128 * 1024).read_to_string(&mut text).is_err() {
        return vec![];
    }
    text.lines().map(str::to_owned).collect()
}
pub(super) fn user_default() -> Option<String> {
    preferences().iter().find_map(|line| {
        let mut fields = line.split_whitespace();
        if fields.next() != Some("Default") {
            return None;
        }
        let name = fields.next()?;
        valid_name(name).then(|| name.into())
    })
}
pub(super) fn apply_user_preferences(
    name: &str,
    options: &mut Options,
    media: &[String],
    sides: &[String],
    color: &[String],
    max_copies: u32,
) {
    for line in preferences() {
        let mut fields = line.split_whitespace();
        if !matches!(fields.next(), Some("Dest" | "Default")) || fields.next() != Some(name) {
            continue;
        }
        for field in fields {
            let Some((key, value)) = field.split_once('=') else {
                continue;
            };
            match key {
                "media" if media.iter().any(|v| v == value) => options.media = value.into(),
                "sides" if sides.iter().any(|v| v == value) => options.sides = value.into(),
                "print-color-mode" if color.iter().any(|v| v == value) => {
                    options.color = value.into()
                }
                "copies" => {
                    if let Ok(n) = value.parse::<u32>() {
                        if (1..=max_copies).contains(&n) {
                            options.copies = n;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

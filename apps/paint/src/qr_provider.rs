//! Finite, offline, no-fork self-executable QR decoding. Only `decode` launches
//! a helper; loading this module and opening Paint do no decode work.
use seeddesk_app_storage::owned_child::{CommandSpec, OwnedChild};
use std::{
    io::{self, Read, Write},
    path::Path,
    process::Stdio,
    sync::mpsc,
    time::Duration,
};

const ARGUMENT: &str = "--seeddesk-paint-qr-decode-v1";
const MAGIC: [u8; 8] = *b"SDQR\0\0\0\x01";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Code {
    Text(String),
    Unreadable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Dimensions,
    NoMemory,
    Decoder,
    Protocol,
    Cancelled,
    Io(String),
}

/// Checks the provider's actual integer representation without allocating.
pub fn validate_dimensions(width: usize, height: usize) -> Result<(), Error> {
    crate::qr_native::dimensions(width, height).map(|_| ())
}
impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dimensions => {
                formatter.write_str("The picture exceeds the QR decoder's numeric representation.")
            }
            Self::NoMemory => formatter.write_str("There is not enough memory to read QR codes."),
            Self::Decoder => formatter.write_str("The QR decoder could not finish."),
            Self::Protocol => formatter.write_str("The QR decoder returned an invalid response."),
            Self::Cancelled => formatter.write_str("QR reading was cancelled."),
            Self::Io(error) => write!(formatter, "The QR helper could not finish: {error}"),
        }
    }
}
impl std::error::Error for Error {}
impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// Called before shell startup. Returns None for ordinary Paint invocation.
/// The private mode reads one framed grayscale request, writes one framed
/// reply, closes its pipes and exits. It never opens a window or forks.
pub fn private_mode() -> Option<i32> {
    let mut arguments = std::env::args_os().skip(1);
    if arguments.next().as_deref() != Some(std::ffi::OsStr::new(ARGUMENT)) {
        return None;
    }
    if arguments.next().is_some() {
        return Some(2);
    }
    Some(if serve(io::stdin().lock(), io::stdout().lock()).is_ok() {
        0
    } else {
        2
    })
}

fn serve(mut input: impl Read, mut output: impl Write) -> Result<(), Error> {
    read_magic(&mut input)?;
    let width = read_u32(&mut input)? as usize;
    let height = read_u32(&mut input)? as usize;
    let (_, _, count) = crate::qr_native::dimensions(width, height)?;
    // Reserve before reading pixels so OOM reports a memory failure instead of a broken pipe.
    let mut pixels = Vec::new();
    let size = u32::try_from(width).ok().zip(u32::try_from(height).ok());
    let answer = match seeddesk_app_media::picture::memory::reserve(&mut pixels, count, size) {
        Ok(()) => {
            pixels.resize(count, 0);
            input.read_exact(&mut pixels)?;
            require_end(&mut input)?;
            let answer = crate::qr_native::decode(width, height, &pixels);
            drop(pixels);
            answer
        }
        Err(_) => Err(Error::NoMemory),
    };
    output.write_all(&MAGIC)?;
    match answer {
        Ok(codes) => {
            output.write_all(&[0])?;
            write_codes(&mut output, &codes)?;
        }
        Err(error) => output.write_all(&[match error {
            Error::NoMemory => 2,
            Error::Dimensions => 1,
            _ => 3,
        }])?,
    }
    output.flush()?;
    Ok(())
}

/// Worker-only: borrows pixels into a scoped pipe writer without cloning; cancellation kills/reaps
/// the no-fork child and joins both pipe threads without blocking the window thread.
/// Numeric/allocation checks are never replaced by deadlines or arbitrary content-size quotas.
pub fn decode(
    width: usize,
    height: usize,
    pixels: &[u8],
    cancelled: impl Fn() -> bool,
) -> Result<Vec<Code>, Error> {
    decode_with(&std::env::current_exe()?, width, height, pixels, cancelled)
}

fn decode_with(
    executable: &Path,
    width: usize,
    height: usize,
    pixels: &[u8],
    cancelled: impl Fn() -> bool,
) -> Result<Vec<Code>, Error> {
    let (_, _, count) = crate::qr_native::dimensions(width, height)?;
    if count != pixels.len() {
        return Err(Error::Dimensions);
    }
    if cancelled() {
        return Err(Error::Cancelled);
    }
    let mut command = CommandSpec::new(executable)?;
    command
        .arg(ARGUMENT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = OwnedChild::spawn(command)?;
    let mut input = child.take_stdin().ok_or(Error::Protocol)?;
    let mut output = child.take_stdout().ok_or(Error::Protocol)?;
    std::thread::scope(|scope| {
        let writer = std::thread::Builder::new()
            .name("paint-qr-input".into())
            .spawn_scoped(scope, move || -> Result<(), Error> {
                input.write_all(&MAGIC)?;
                input.write_all(&(width as u32).to_le_bytes())?;
                input.write_all(&(height as u32).to_le_bytes())?;
                input.write_all(pixels)?;
                Ok(()) // input closes here, before decoding starts
            })?;
        let (send, receive) = mpsc::sync_channel(1);
        let reader = match std::thread::Builder::new()
            .name("paint-qr-output".into())
            .spawn_scoped(scope, move || {
                let result = read_reply(&mut output);
                let _ = send.send(result);
            }) {
            Ok(reader) => reader,
            Err(error) => {
                child.terminate_and_wait()?;
                let _ = writer.join();
                return Err(error.into());
            }
        };
        let answer = loop {
            if cancelled() {
                child.request_stop();
                break Err(Error::Cancelled);
            }
            match receive.recv_timeout(Duration::from_millis(20)) {
                Ok(answer) => break answer,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break Err(Error::Protocol),
            }
        };
        if answer.is_err() {
            child.request_stop();
        }
        let status = child.wait(); // reap receipt, never just a stop request
        let written = writer.join().map_err(|_| Error::Protocol)?;
        reader.join().map_err(|_| Error::Protocol)?;
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let codes = answer?;
        written?;
        if !status?.success() {
            return Err(Error::Decoder);
        }
        Ok(codes)
    })
}

fn read_magic(input: &mut impl Read) -> Result<(), Error> {
    let mut magic = [0; 8];
    input.read_exact(&mut magic)?;
    if magic != MAGIC {
        return Err(Error::Protocol);
    }
    Ok(())
}
fn read_u32(input: &mut impl Read) -> Result<u32, Error> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}
fn read_length(input: &mut impl Read) -> Result<usize, Error> {
    let mut bytes = [0; 8];
    input.read_exact(&mut bytes)?;
    usize::try_from(u64::from_le_bytes(bytes)).map_err(|_| Error::NoMemory)
}
fn require_end(input: &mut impl Read) -> Result<(), Error> {
    let mut byte = [0];
    if input.read(&mut byte)? != 0 {
        return Err(Error::Protocol);
    }
    Ok(())
}
fn write_codes(output: &mut impl Write, codes: &[Code]) -> Result<(), Error> {
    output.write_all(&(codes.len() as u64).to_le_bytes())?;
    for code in codes {
        let (valid, bytes) = match code {
            Code::Text(text) => (1, text.as_bytes()),
            Code::Unreadable => (0, &[][..]),
        };
        output.write_all(&[valid])?;
        output.write_all(&(bytes.len() as u64).to_le_bytes())?;
        output.write_all(bytes)?;
    }
    Ok(())
}
fn read_reply(input: &mut impl Read) -> Result<Vec<Code>, Error> {
    read_magic(input)?;
    let mut status = [0];
    input.read_exact(&mut status)?;
    match status[0] {
        0 => {}
        1 => return Err(Error::Dimensions),
        2 => return Err(Error::NoMemory),
        3 => return Err(Error::Decoder),
        _ => return Err(Error::Protocol),
    }
    let count = read_length(input)?;
    let mut codes = Vec::new();
    codes
        .try_reserve_exact(count)
        .map_err(|_| Error::NoMemory)?;
    for _ in 0..count {
        let mut valid = [0];
        input.read_exact(&mut valid)?;
        let length = read_length(input)?;
        match valid[0] {
            0 if length == 0 => codes.push(Code::Unreadable),
            1 => {
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(length)
                    .map_err(|_| Error::NoMemory)?;
                bytes.resize(length, 0);
                input.read_exact(&mut bytes)?;
                codes.push(Code::Text(
                    String::from_utf8(bytes).map_err(|_| Error::Protocol)?,
                ));
            }
            _ => return Err(Error::Protocol),
        }
    }
    require_end(input)?;
    Ok(codes)
}

#[cfg(test)]
#[path = "qr_native_tests.rs"]
mod tests;

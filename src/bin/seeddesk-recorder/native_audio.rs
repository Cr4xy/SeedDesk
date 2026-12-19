//! Each consented source has a native reader of its own. The parent retains
//! its PID until Stop and can kill it while the video encoder is blocked.

use super::*;
use seeddesk_sound::{
    recording::{ConsentPcm, Recording},
    Client, Connection,
};

const SOURCE_REPLY: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("recorder.audio_source_reply");

fn scratch_slot() -> io::Result<Slot> {
    SlotRange::RECORDING_FILES.slot(0)
}

pub(super) fn record(arguments: &[OsString]) -> Result<()> {
    let [source, consent, descriptor] = arguments else {
        bail!("audio requires its source, consent and private scratch descriptor");
    };
    validate_source_name(source)?;
    anyhow::ensure!(!source.is_empty(), "audio requires a consented source");
    let descriptor = descriptor
        .to_str()
        .and_then(|text| text.parse::<i32>().ok())
        .filter(|descriptor| *descriptor == scratch_slot().map_or(-1, Slot::number))
        .context("invalid private scratch descriptor")?;
    // SAFETY: fcntl checks the supplied integer, including a closed descriptor.
    // Only a successful duplicate becomes owned; the supplied fd stays borrowed.
    let duplicate = unsafe { libc::fcntl(descriptor, libc::F_DUPFD_CLOEXEC, 3) };
    if duplicate < 0 {
        return Err(std::io::Error::last_os_error()).context("duplicate audio scratch");
    }
    // SAFETY: the successful fcntl returned a new owned descriptor.
    let file = unsafe { File::from_raw_fd(duplicate) };
    anyhow::ensure!(
        file.metadata()?.is_file(),
        "audio scratch is not a regular file"
    );
    // Use parent-resolved consent origin verbatim; child fallback would erase launch-delay offset.
    let now = seeddesk::clock::behaviour();
    let now_micros =
        monotonic_micros_now().ok_or_else(|| classified(RecordingFailure::AudioLost))?;
    let consent_micros = consent
        .to_str()
        .and_then(|text| text.parse::<u64>().ok())
        .ok_or_else(|| classified(RecordingFailure::AudioLost))?;
    let behind = now_micros
        .checked_sub(consent_micros)
        .ok_or_else(|| classified(RecordingFailure::AudioLost))?;
    let started = now
        .checked_sub(Duration::from_micros(behind))
        .ok_or_else(|| classified(RecordingFailure::AudioLost))?;
    let client = Client {
        name: "Screen recording",
        id: "org.seeddesk.ScreenRecorder",
        icon: None,
    };
    let connection = Connection::open_with_clock(
        &seeddesk_sound::socket_path(),
        &client,
        35,
        Duration::from_millis(20),
        || SOURCE_REPLY.now(),
    )
    .context(ClassifiedFailure(RecordingFailure::AudioLost))?;
    let mut reader = Recording::create(connection, source.as_bytes())
        .context(ClassifiedFailure(RecordingFailure::AudioLost))?;
    let mut pcm = ConsentPcm::new(file);
    loop {
        if let Some(block) = reader
            .read(|| seeddesk::clock::behaviour_since(started))
            .context(ClassifiedFailure(RecordingFailure::AudioLost))?
        {
            pcm.append(block)
                .context(ClassifiedFailure(RecordingFailure::AudioLost))?;
        }
    }
}

/// This program's `audio` reader of `source`, in this process's environment
/// and directory, with `scratch` at its slot.
pub(super) fn command<'a>(
    source: &OsStr,
    consent: &OsStr,
    scratch: &'a File,
) -> Result<ChildCommand<'a>> {
    let slot = scratch_slot()?;
    let arguments = vec![
        OsString::from("audio"),
        source.to_owned(),
        consent.to_owned(),
        ChildValue::number(slot).render(),
    ];
    let mut command = Command::new(env::current_exe()?);
    #[cfg(all(test, feature = "harness-clock"))]
    {
        use seeddesk_test_seal::media::{Invocation, CHILD};
        // The Rust test runner writes banners to stdout. PCM has its own
        // inherited regular-file descriptor, so those bytes cannot become sound.
        command.args([
            "--exact",
            "native_tests::recorder_process",
            "--ignored",
            "--nocapture",
        ]);
        command.env(
            CHILD,
            serde_json::to_string(&Invocation {
                arguments,
                control: None,
                packets: None,
                encoder_fixture: None,
            })?,
        );
    }
    #[cfg(not(all(test, feature = "harness-clock")))]
    command.args(arguments);
    let mut launch: ChildCommand<'a> = launch_of(&command);
    launch.inherit(scratch.as_fd(), slot);
    Ok(launch)
}

pub(super) fn spawn(command: &ChildCommand<'_>) -> io::Result<Child> {
    let mut command = command.prepare()?;
    command
        .command()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(all(test, feature = "harness-clock"))]
    command.command().stderr(Stdio::inherit());
    command.spawn()
}

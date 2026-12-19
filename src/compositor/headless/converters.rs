//! The process boundary of a declared clipboard converter in a sealed session.
//!
//! This is a registry stand-in, not a conversion result: a Rust child reads
//! the worker's real input pipe and hashes the bytes it was actually given.
//! The broker still selects the converter, exchanges both pipes, checks its
//! exit, publishes completion and answers/caches every waiting paste. OCR is
//! tested by Text from Picture against rendered pictures in its own package.

use super::*;

const CONVERTER_ROLE: &str = "compositor::headless::converters::converter_process";
const CONVERTER_RECORD: &str = "SEEDDESK_HEADLESS_CONVERTER_RECORD";
const CONVERTER_APPLICATION: &str = "SEEDDESK_HEADLESS_CONVERTER_APPLICATION";
const CONVERTER_PARAMETERS: &str = "SEEDDESK_HEADLESS_CONVERTER_PARAMETERS";

pub(in crate::compositor) fn spawn(
    runtime: &Runtime,
    application: &ActiveApplication,
    parameters: &BTreeMap<String, Vec<u8>>,
) -> Result<StartedApplication> {
    assert!(
        runtime.application_session.harness.is_some(),
        "a converter stand-in requires a harnessed application session"
    );
    ensure!(
        runtime
            .launch_stub
            .as_ref()
            .is_some_and(|stub| stub.converters.contains(&application.spec.id)),
        "the headless session declared no converter stand-in for {:?}",
        application.spec.id
    );
    // Redirect test-runner stdout to /dev/null so only converter output uses fd 3.
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", &format!(
            "exec 3>&1 >/dev/null; exec \"$0\" --exact {CONVERTER_ROLE} --nocapture --test-threads=1"
        )])
        .arg(std::env::current_exe().context("locate the Rust converter stand-in")?)
        .env(CONVERTER_RECORD, record_path(runtime))
        .env(CONVERTER_APPLICATION, &application.spec.id)
        .env(CONVERTER_PARAMETERS, serde_json::to_string(parameters)?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .process_group(0);
    // Unbound datagram never delivers input or EOF, so guard cancellation stops its worker cleanly.
    let listener = std::os::unix::net::UnixDatagram::unbound()
        .context("create the converter stand-in's quiet guard endpoint")?;
    let socket_guard = ApplicationSocketGuard::start(listener.into(), &application.spec.id, None)?;
    let child = command
        .spawn()
        .context("start the Rust converter stand-in")?;
    Ok(StartedApplication {
        admission: None,
        child: child.into(),
        socket_guard,
        output: None,
    })
}

pub(super) fn record_path(runtime: &Runtime) -> PathBuf {
    runtime
        .application_runtime_root
        .join("converter-invocations.jsonl")
}

/// A subprocess role; the ordinary test run has no process to serve.
#[test]
fn converter_process() {
    let Some(record) = std::env::var_os(CONVERTER_RECORD) else {
        return;
    };
    assert!(
        seeddesk_test_seal::is_sealed(),
        "the converter left its parent's seal"
    );
    let mut source = Vec::new();
    io::stdin()
        .read_to_end(&mut source)
        .expect("read the actual conversion input");
    let invocation = serde_json::json!({
        "application": std::env::var(CONVERTER_APPLICATION).expect("the declared converter"),
        "parameters": serde_json::from_str::<serde_json::Value>(
            &std::env::var(CONVERTER_PARAMETERS).expect("the converter's launch parameters")
        ).expect("valid launch parameters"),
        "input": source,
    });
    let mut record = OpenOptions::new()
        .create(true)
        .append(true)
        .open(record)
        .expect("record the converter invocation");
    writeln!(record, "{invocation}").expect("write the converter invocation");
    // SAFETY: the launcher passed this process its output pipe as fd 3.
    let mut output = unsafe { File::from_raw_fd(3) };
    writeln!(output, "{}", crate::digest::hex(Sha256::digest(&source)))
        .expect("write the derived text");
}

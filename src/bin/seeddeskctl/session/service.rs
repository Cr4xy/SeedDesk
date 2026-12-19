//! Account supervision report identity.
use anyhow::{Context, Result};
use uuid::Uuid;
pub(crate) fn new_run_id() -> String {
    Uuid::new_v4().to_string()
}
pub(crate) fn write_automatic_report_completion(
    run: &str,
    invocation: Option<&str>,
    destination: &mut impl std::io::Write,
) {
    // Optional diagnostic publication must not change the hook's result.
    let record = (|| -> Result<String> {
        let invocation = Uuid::parse_str(invocation.context("missing invocation")?)?;
        let run = Uuid::parse_str(run)?;
        let boot =
            Uuid::parse_str(std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim())?;
        anyhow::ensure!(
            !invocation.is_nil() && !run.is_nil() && !boot.is_nil(),
            "empty identity"
        );
        let pid = std::process::id() as i32;
        let birth = super::retirement::process_birth(pid)?.context("missing hook birth")?;
        let monotonic = u64::try_from(seeddesk::clock::measurement_monotonic().as_micros())?;
        anyhow::ensure!(
            pid > 1 && birth > 0 && monotonic > 0,
            "missing hook timing identity"
        );
        Ok(serde_json::to_string(&serde_json::json!({
            "event": "automatic_crash_report_completed",
            "boot": boot.simple().to_string(),
            "invocation": invocation.simple().to_string(),
            "run": run.to_string(),
            "pid": pid,
            "start_ticks": birth,
            "monotonic_us": monotonic,
        }))?)
    })();
    if let Ok(record) = record {
        let _ = writeln!(destination, "{record}");
    }
}

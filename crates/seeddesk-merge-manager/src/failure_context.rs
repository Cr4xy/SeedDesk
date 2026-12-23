//! What a repair chat is told about a failed gate, read once from its log.
//!
//! The job gate frames every failure it finds in a job's complete log
//! (`scripts/test_failure_diagnostics.py`). Those frames and the names of the
//! failed jobs are copied here, bounded, as data for the repair's agent.

use super::*;
use seeddesk_workflow::merge_manager_protocol::{BatchedProposal, ValidationFailureContext};

const DIAGNOSTIC_BEGIN: &str = "Failed test diagnostic: ";
const DIAGNOSTIC_END: &str = "End of failed test diagnostic.";
const MAX_FAILED_JOBS: usize = 32;
const MAX_JOB_BYTES: usize = 200;
const MAX_EXCERPT_BYTES: usize = 1536;
const MAX_DIAGNOSTICS_BYTES: usize = 6 * 1024;

/// The context of the gate that rejected `integration_oid`, whose complete
/// output is `log`. A log that cannot be read leaves only the proposals: the
/// repair's instruction names the log either way.
pub(super) fn validation_failure_context(
    state: &PersistentState,
    log: Option<&str>,
) -> ValidationFailureContext {
    let (failed_jobs, diagnostics) = log.map(read_failures).unwrap_or_default();
    ValidationFailureContext {
        failed_jobs,
        diagnostics,
        proposals: state
            .proposals
            .iter()
            .filter(|proposal| matches!(proposal.status, ProposalStatus::Integrated { .. }))
            .map(|proposal| BatchedProposal {
                title: proposal.title.clone(),
                chat_id: proposal.chat_id.clone(),
                commit_oid: proposal.commit_oid.clone(),
            })
            .collect(),
    }
}

/// The output of the gate that rejected exactly `integration_oid`.
pub(super) fn failed_validation_log(shared: &Shared, integration_oid: &str) -> Option<String> {
    let path = shared
        .lock_state()
        .ok()?
        .persistent
        .integration
        .validation
        .as_ref()
        .filter(|validation| validation.oid == integration_oid)?
        .output_path
        .clone();
    #[allow(clippy::disallowed_methods)]
    // host-open: the manager's own validation folder, which every sandbox hides
    let file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_CHILD_LOG_BYTES as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The failed jobs and framed diagnostics of a gate's output, in the order
/// the gate printed them, each once.
fn read_failures(log: &str) -> (Vec<String>, String) {
    let mut jobs: Vec<String> = Vec::new();
    let mut excerpts: Vec<(String, String)> = Vec::new();
    let mut frame: Option<(String, String)> = None;
    for line in log.lines() {
        if line.starts_with(DIAGNOSTIC_BEGIN) {
            frame = Some((line.to_owned(), String::new()));
            continue;
        }
        if let Some((header, body)) = &mut frame {
            if line == DIAGNOSTIC_END {
                if !excerpts.iter().any(|(known, _)| known == header) {
                    excerpts.push((std::mem::take(header), std::mem::take(body)));
                }
                frame = None;
                continue;
            }
            if line.starts_with("    ") || line.starts_with("Complete test log: ") {
                body.push_str(line);
                body.push('\n');
                continue;
            }
            // An interrupted frame is no evidence of its own.
            frame = None;
        }
        if let Some(job) = failed_job(line) {
            if jobs.len() < MAX_FAILED_JOBS && !jobs.iter().any(|known| known == job) {
                jobs.push(job.to_owned());
            }
        }
    }

    let mut diagnostics = String::new();
    let mut left_out = 0_usize;
    for (header, body) in excerpts {
        let excerpt = shortened(&bounded(&format!("{header}\n{body}")));
        if diagnostics.len() + excerpt.len() > MAX_DIAGNOSTICS_BYTES {
            left_out += 1;
        } else {
            diagnostics.push_str(&excerpt);
        }
    }
    if left_out > 0 {
        diagnostics.push_str(&format!(
            "[{left_out} more failure diagnostics are in the complete output.]\n"
        ));
    }
    (jobs, diagnostics)
}

/// The job a gate's own unindented `FAILED:` line names; a job's copied
/// output is indented and names none.
fn failed_job(line: &str) -> Option<&str> {
    let job = line
        .strip_prefix("FAILED: ")?
        .split([' ', ':'])
        .next()
        .unwrap_or_default();
    (!job.is_empty()
        && job.len() <= MAX_JOB_BYTES
        && job
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'))
    .then_some(job)
}

fn shortened(excerpt: &str) -> String {
    if excerpt.len() <= MAX_EXCERPT_BYTES {
        return excerpt.to_owned();
    }
    let mut kept = String::new();
    for line in excerpt.split_inclusive('\n') {
        let room = MAX_EXCERPT_BYTES - kept.len();
        if line.len() > room {
            // One endless line still leaves its beginning.
            kept.extend(
                line.char_indices()
                    .take_while(|(at, c)| at + c.len_utf8() <= room)
                    .map(|(_, c)| c),
            );
            break;
        }
        kept.push_str(line);
    }
    if !kept.ends_with('\n') {
        kept.push('\n');
    }
    kept.push_str("    [shortened]\n");
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    const GATE: &str = "\
tests-fine passed in 3 s; its proof is recorded.
Failed test diagnostic: session::tests::comes_back [tests-app-calculator]
Complete test log: /w/.artifacts/test-jobs/runs/tests-app-calculator/output.log
    thread 'session::tests::comes_back' panicked at src/session.rs:467:9:
    it waits for the copy
End of failed test diagnostic.
FAILED: tests-app-calculator failed with status 101. No further job starts.
The last 2 lines of it:
    FAILED: not-a-job failed with status 1.
    test result: FAILED. 646 passed; 1 failed
Failed test diagnostic: session::tests::comes_back [tests-app-calculator]
    thread 'session::tests::comes_back' panicked at src/session.rs:467:9:
End of failed test diagnostic.
Failed test diagnostic: interrupted [tests-other]
    half a frame
FAILED: py-records: its proof was not recorded
The job gate failed: tests-app-calculator, py-records failed.
";

    #[test]
    fn a_gates_failed_jobs_and_framed_diagnostics_are_each_read_once() {
        let (jobs, diagnostics) = read_failures(GATE);
        assert_eq!(jobs, ["tests-app-calculator", "py-records"]);
        assert_eq!(
            diagnostics,
            "Failed test diagnostic: session::tests::comes_back [tests-app-calculator]\n\
             Complete test log: /w/.artifacts/test-jobs/runs/tests-app-calculator/output.log\n    \
             thread 'session::tests::comes_back' panicked at src/session.rs:467:9:\n    \
             it waits for the copy\n"
        );
        assert_eq!(read_failures("make: nothing framed\n"), Default::default());
    }

    #[test]
    fn a_gate_with_endless_failures_leaves_a_bounded_digest() {
        let mut log = String::new();
        for number in 0..200 {
            log.push_str(&format!(
                "Failed test diagnostic: tests::case_{number} [tests-{number}]\n    {}\n\
                 End of failed test diagnostic.\nFAILED: tests-{number} failed with status 1.\n",
                "ü".repeat(4000)
            ));
        }
        let (jobs, diagnostics) = read_failures(&log);
        assert_eq!(jobs.len(), MAX_FAILED_JOBS);
        assert!(diagnostics.len() < MAX_DIAGNOSTICS_BYTES + 100);
        assert!(diagnostics.starts_with("Failed test diagnostic: tests::case_0 [tests-0]\n    ü"));
        assert!(diagnostics.contains("    [shortened]\n"));
        assert!(diagnostics.ends_with("more failure diagnostics are in the complete output.]\n"));
    }
}

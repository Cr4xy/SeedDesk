//! Why a chat's VM lab stopped, in words the chat can read whole.
//!
//! A failed lab answers its chat with one bounded sentence, and the guest's
//! scratch stays on the host where no sandbox reaches it. Neither can hold an
//! error chain that ends in a whole Python traceback, and the one part of a
//! traceback that says what failed is its last line. So the sentence leads
//! with the failure's own message, and the complete report — the error chain
//! and everything the VM substrate wrote while it planned the boot — goes into
//! the chat's own worktree below [`VM_FAILURE_REPORT_DIRECTORY`], which Git
//! ignores, the chat reads, and its siblings read through the worktree list.

use std::path::Path;

use anyhow::{Context, Result};

use super::planning::{EmulatorStderr, VmPlanFailure};
use super::process::{bounded, without_host_paths};

pub(super) const VM_FAILURE_REPORT_DIRECTORY: &str = ".artifacts/vm-lab-failures";
const RETAINED_VM_FAILURE_REPORTS: usize = 8;
pub(super) const MAX_CHAT_REASON_BYTES: usize = 1024;
const REPORT_SUFFIX: &str = ".log";
const LABEL: &str = "retained VM lab failure reports";

pub(super) struct FailedGuest<'a> {
    pub(super) chat: &'a str,
    pub(super) epoch: u64,
    pub(super) incarnation: u64,
    pub(super) revision: &'a str,
    pub(super) profile: &'a str,
    pub(super) failed_unix_ms: u64,
}

/// The file name one failure's report is kept under. Names sort by time.
pub(super) fn report_name(guest: &FailedGuest<'_>) -> String {
    format!(
        "{:013}-incarnation-{}{REPORT_SUFFIX}",
        guest.failed_unix_ms, guest.incarnation
    )
}

/// Everything a chat may read about one failure. Host paths are removed as
/// they are from the sentence the chat is given; the substrate writes the
/// paths inside the canonical checkout relative to it, so those remain.
pub(super) fn report_text(guest: &FailedGuest<'_>, error: &anyhow::Error) -> String {
    let mut text = format!(
        "SeedDesk VM lab failure report\n\
         chat: {}\n\
         grant epoch: {}, guest incarnation: {}\n\
         revision: {}, profile: {}\n\
         failed at: {} (Unix milliseconds)\n\
         The guest's own scratch was kept on the host; this report is the part of it a \
         chat can read.\n\n\
         What failed:\n{error:#}\n",
        guest.chat,
        guest.epoch,
        guest.incarnation,
        guest.revision,
        guest.profile,
        guest.failed_unix_ms,
    );
    if let Some(plan) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<VmPlanFailure>())
    {
        text.push_str(
            "\nWhat the VM substrate wrote while it planned this boot (relative paths are \
             inside the canonical checkout):\n",
        );
        text.push_str(&plan.output);
        if !plan.output.ends_with('\n') {
            text.push('\n');
        }
    }
    if let Some(emulator) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<EmulatorStderr>())
    {
        text.push_str(
            "\nWhat the emulator and its sandbox wrote on standard error (newest part):\n",
        );
        text.push_str(&emulator.0);
        if !emulator.0.ends_with('\n') {
            text.push('\n');
        }
    }
    if let Some(captured) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<crate::workspace::CommandCaptureFailure>())
    {
        match &captured.stderr {
            Ok((bytes, truncated)) => {
                text.push_str(&format!(
                    "\nCaptured planner stderr before the command stopped ({} bytes, \
                     truncated: {truncated}; final in-flight output may be absent):\n",
                    bytes.len(),
                ));
                text.push_str(&String::from_utf8_lossy(bytes));
                if !bytes.ends_with(b"\n") {
                    text.push('\n');
                }
            }
            Err(problem) => {
                text.push_str(&format!("\nPlanner stderr was unavailable: {problem}\n"));
            }
        }
    }
    without_host_paths(&text)
}

pub(super) fn retain_report(worktree: &Path, name: &str, text: &str) -> Result<String> {
    // Sandboxes can write the worktree, so open and write via HeldDirectory to prevent symlink
    // traversal.
    let directory = crate::HeldDirectory::open(worktree, LABEL)?
        .child(VM_FAILURE_REPORT_DIRECTORY, crate::Create::IfMissing)?;
    prune_reports(&directory);
    directory
        .replace(name, text.as_bytes())
        .context("write the VM lab failure report")?;
    Ok(format!("{VM_FAILURE_REPORT_DIRECTORY}/{name}"))
}

/// Make room for one more report, keeping [`RETAINED_VM_FAILURE_REPORTS`]
/// counting it. Only this user's regular files named like a report go.
fn prune_reports(directory: &crate::HeldDirectory) {
    let Ok(entries) = directory.entries() else {
        return;
    };
    let mut reports: Vec<std::ffi::OsString> = entries
        .flatten()
        .map(|entry| entry.file_name())
        .filter(|name| {
            name.to_str()
                .is_some_and(|name| name.ends_with(REPORT_SUFFIX) && name.contains("-incarnation-"))
        })
        .filter(|name| matches!(directory.entry(name), Ok(Some(crate::EntryKind::File))))
        .collect();
    reports.sort();
    let surplus = reports
        .len()
        .saturating_sub(RETAINED_VM_FAILURE_REPORTS.saturating_sub(1));
    for report in reports.into_iter().take(surplus) {
        let _ = directory.remove_file(report);
    }
}

/// The sentence a chat is given: the failure's own message first, then where
/// its complete report is, within [`MAX_CHAT_REASON_BYTES`] whatever the
/// message's length, so the pointer to the whole is never what gets cut.
pub(super) fn chat_reason(error: &anyhow::Error, report: Option<&str>, retained: bool) -> String {
    let mut pointer = String::new();
    if let Some(report) = report {
        pointer.push_str(&format!(
            " The complete report is in {report} in this chat's worktree."
        ));
    }
    if retained {
        pointer.push_str(" (everything the guest wrote was kept)");
    }
    let headline = without_host_paths(&format!("{error:#}"));
    let budget = MAX_CHAT_REASON_BYTES.saturating_sub(pointer.len() + "…".len());
    format!("{}{pointer}", bounded(&headline, budget))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn guest(failed_unix_ms: u64, incarnation: u64) -> FailedGuest<'static> {
        FailedGuest {
            chat: "00000000000000000000000000000008",
            epoch: 3,
            incarnation,
            revision: "dc4e304b4e016d0d34373acd3cfc6b1ca313c956",
            profile: "normal",
            failed_unix_ms,
        }
    }

    #[test]
    fn a_long_failure_keeps_its_beginning_and_the_way_to_the_whole() {
        let error = anyhow::anyhow!("{} the end", "a failure that says a great deal ".repeat(80));
        let reason = chat_reason(
            &error,
            Some(".artifacts/vm-lab-failures/0000000000001-incarnation-2.log"),
            true,
        );
        assert!(reason.len() <= MAX_CHAT_REASON_BYTES, "{}", reason.len());
        assert!(reason.starts_with("a failure that says"), "{reason}");
        assert!(
            reason.ends_with(
                " The complete report is in \
                 .artifacts/vm-lab-failures/0000000000001-incarnation-2.log in this chat's \
                 worktree. (everything the guest wrote was kept)"
            ),
            "{reason}"
        );
    }

    #[test]
    fn a_stopped_plans_report_keeps_capped_stderr_and_removes_host_paths() {
        let error = anyhow::Error::new(crate::workspace::CommandCaptureFailure {
            cause: anyhow::anyhow!("planning did not finish"),
            stderr: Ok((
                b"phase=cache-validation /private/host/cache\n".to_vec(),
                true,
            )),
        })
        .context("run a plan");
        let report = report_text(&guest(1, 1), &error);
        assert!(
            report.contains("run a plan: planning did not finish"),
            "{report}"
        );
        assert!(report.contains("truncated: true"), "{report}");
        assert!(report.contains("phase=cache-validation <path>"), "{report}");
        assert!(!report.contains("/private/"), "{report}");

        let error = anyhow::Error::new(crate::workspace::CommandCaptureFailure {
            cause: anyhow::anyhow!("planning stopped"),
            stderr: Err("reader failed at /private/pipe".to_owned()),
        });
        let report = report_text(&guest(1, 1), &error);
        assert!(report.contains("Planner stderr was unavailable: reader failed at <path>"));
        assert!(
            !report.contains("0 bytes"),
            "an unread pipe is not empty: {report}"
        );
    }

    #[test]
    fn an_emulators_standard_error_is_reported_under_its_own_heading_without_host_paths() {
        let error = anyhow::Error::new(EmulatorStderr(
            "qemu-system-x86_64: Could not open '/private/host/cache/extra.img'\n".to_owned(),
        ))
        .context("the guest ended before it could be reached: exit status: 1");
        let report = report_text(&guest(1, 1), &error);
        let heading = "What the emulator and its sandbox wrote on standard error (newest part):\n";
        let written = &report[report.find(heading).expect(&report) + heading.len()..];
        assert!(
            written.starts_with("qemu-system-x86_64: Could not open '<path>'\n"),
            "{report}"
        );
        assert!(!report.contains("/private/"), "{report}");
    }

    #[test]
    fn a_report_is_kept_in_the_worktree_and_only_the_newest_stay() {
        let worktree = tempfile::tempdir().unwrap();
        let error = anyhow::anyhow!("the guest never answered on /run/private/socket");
        let mut kept = Vec::new();
        for index in 0..RETAINED_VM_FAILURE_REPORTS as u64 + 3 {
            let failed = guest(1_791_091_171_000 + index, index);
            kept.push(
                retain_report(
                    worktree.path(),
                    &report_name(&failed),
                    &report_text(&failed, &error),
                )
                .unwrap(),
            );
        }
        let directory = worktree.path().join(VM_FAILURE_REPORT_DIRECTORY);
        let mut names: Vec<String> = fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        let newest: Vec<String> = kept[kept.len() - RETAINED_VM_FAILURE_REPORTS..]
            .iter()
            .map(|path| path.rsplit('/').next().unwrap().to_owned())
            .collect();
        assert_eq!(names, newest);
        let text = fs::read_to_string(worktree.path().join(kept.last().unwrap())).unwrap();
        assert!(text.contains("guest incarnation: 10"), "{text}");
        assert!(
            text.contains("the guest never answered on <path>"),
            "host paths stay out of what a chat reads: {text}"
        );
    }

    #[test]
    fn a_report_replaces_a_link_at_its_name_and_refuses_a_linked_folder() {
        let temporary = tempfile::tempdir().unwrap();
        let worktree = temporary.path().join("worktree");
        let outside = temporary.path().join("outside");
        fs::create_dir_all(worktree.join(VM_FAILURE_REPORT_DIRECTORY)).unwrap();
        fs::create_dir(&outside).unwrap();
        let target = outside.join("target");
        seeddesk_atomic_file::write(&target, "kept").unwrap();
        let name = "0000000000001-incarnation-1.log";
        std::os::unix::fs::symlink(
            &target,
            worktree.join(VM_FAILURE_REPORT_DIRECTORY).join(name),
        )
        .unwrap();
        retain_report(&worktree, name, "report").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "kept");
        let written = worktree.join(VM_FAILURE_REPORT_DIRECTORY).join(name);
        assert!(!fs::symlink_metadata(&written)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&written).unwrap(), "report");

        fs::remove_dir_all(worktree.join(".artifacts")).unwrap();
        std::os::unix::fs::symlink(&outside, worktree.join(".artifacts")).unwrap();
        let error = retain_report(&worktree, name, "report").unwrap_err();
        assert!(
            format!("{error:#}").contains(&format!(
                "{} is in the way",
                worktree.join(".artifacts").display()
            )),
            "{error:#}"
        );
        assert_eq!(
            fs::read_dir(&outside).unwrap().count(),
            1,
            "nothing is created outside the worktree"
        );
    }
}

//! Bounded guest execution and structured diagnostics.

use std::time::Duration;

use anyhow::{ensure, Result};
use serde_json::{json, Value};

use super::super::guest::Guest;
use super::super::guest::GUEST_COMMAND_TIMEOUT;
use super::super::process::shell_quote;
use super::super::process::without_host_paths;
use super::super::process::{bounded, CapturedCommandOutput};
use super::super::request::VmRequestStop;
use crate::vm_bridge::{
    VmDiagnosticKind, VmDiagnosticOrder, VmDiagnosticProcessScope, VmDiagnosticQuery,
    VmDiagnosticRetain, VmDiagnosticSeverity, VmPortalOutcome, VmPortalReply, MAX_DIAGNOSTIC_BYTES,
};

pub(in super::super) fn guest_exec(
    guest: &Guest,
    command: &str,
    timeout_ms: u64,
    max_output_bytes: u32,
    root: bool,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    let started = seeddesk_core::clock::measurement();
    let shell = format!("sh -lc {}", shell_quote(command));
    let command = if root {
        format!("sudo -- {shell}")
    } else {
        shell
    };
    let capture =
        guest.ssh_capture_while_authorized(&command, Duration::from_millis(timeout_ms), stop)?;
    Ok(guest_exec_reply(
        capture,
        usize::try_from(max_output_bytes)?,
        root,
        u64::try_from(seeddesk_core::clock::measured_since(started).as_millis())
            .unwrap_or(u64::MAX),
    ))
}

fn guest_exec_reply(
    capture: CapturedCommandOutput,
    limit: usize,
    root: bool,
    elapsed_ms: u64,
) -> VmPortalReply {
    let output = capture.output;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout_truncated = capture.stdout_truncated || stdout.len() > limit;
    let stderr_truncated = capture.stderr_truncated || stderr.len() > limit;
    let code = output.status.code();
    VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!(
            "The guest command finished {} in {elapsed_ms} ms.",
            code.map_or_else(
                || "after a signal".to_owned(),
                |code| format!("with status {code}")
            ),
        ),
        json!({
            "status": code,
            "success": output.status.success(),
            "stdout": bounded(&stdout, limit),
            "stderr": bounded(&stderr, limit),
            "stdout_truncated": stdout_truncated,
            "stderr_truncated": stderr_truncated,
            "elapsed_ms": elapsed_ms,
            "root": root,
        }),
    )
}

/// Omit command lines and executable paths; derive app labels only from SeedDesk's private runtime
/// env var and treat focused scope as a relevance filter, not process ownership.
pub(in super::super) const PROCESS_DIAGNOSTIC: &str = concat!(
    r#"
wanted_pid=$1
wanted_application=$2
scope=$3
printf '%7s %7s %-12s %-6s %9s %-20s %s\n' PID PPID USER STAT ELAPSED COMMAND APPLICATION
for directory in /proc/[0-9]*; do
    pid=${directory#/proc/}
    [ -z "$wanted_pid" ] || [ "$pid" = "$wanted_pid" ] || continue

    runtime=$({ tr '\0' '\n' <"$directory/environ"; } 2>/dev/null |
        sed -n 's/^XDG_RUNTIME_DIR=//p' | head -n 1)
    application=-
    case $runtime in
    "#,
    seeddesk_core::seeddesk_location!(APPLICATION_RUNTIME_DIRECTORY),
    r#"/*)
        name=${runtime#"#,
    seeddesk_core::seeddesk_location!(APPLICATION_RUNTIME_DIRECTORY),
    r#"/}
        case $name in */*) name=;; esac
        serial=
        candidate=
        case $name in
        *-*) serial=${name%%-*}; candidate=${name#*-};;
        esac
        case $serial in '' | *[!0-9]*) candidate=;; esac
        case $candidate in
        '' | -* | *- | *--* | *[!a-z0-9-]*) candidate=;;
        esac
        [ -n "$candidate" ] && application=$candidate
        ;;
    esac
    [ -z "$wanted_application" ] || [ "$application" = "$wanted_application" ] || continue

    row=$(ps -q "$pid" -o pid=,ppid=,user=,stat=,etimes=,comm= 2>/dev/null) || continue
    command=$(printf '%s\n' "$row" | awk '{print $6}')
    if [ "$scope" = seeddesk ]; then
        relevant=false
        case $runtime in "#,
    seeddesk_core::seeddesk_location!(RUNTIME_DIRECTORY),
    r#" | "#,
    seeddesk_core::seeddesk_location!(RUNTIME_DIRECTORY),
    r#"/*) relevant=true;; esac
        case $command in seeddesk | seeddesk-* | Xwayland) relevant=true;; esac
        [ "$relevant" = true ] || continue
    fi
    printf '%s %s\n' "$row" "$application"
done | sort -n
"#
);

#[derive(Debug)]
pub(in super::super) struct DiagnosticPlan {
    pub(in super::super) command: String,
    pub(in super::super) selection: Value,
    pub(in super::super) structured_journal: Option<StructuredJournalSelection>,
    /// Restore the requested presentation order after selecting that edge.
    pub(in super::super) reverse_after_truncation: bool,
    pub(in super::super) retained_edge: &'static str,
}

#[derive(Debug)]
pub(in super::super) struct StructuredJournalSelection {
    pub(in super::super) event: Option<String>,
    pub(in super::super) application_id: Option<String>,
}

pub(in super::super) fn diagnostic_plan(
    kind: VmDiagnosticKind,
    query: &VmDiagnosticQuery,
) -> Result<DiagnosticPlan> {
    query.validate(kind)?;
    let order = query.order.unwrap_or(VmDiagnosticOrder::OldestFirst);
    let retain = query.retain.unwrap_or(VmDiagnosticRetain::Newest);
    let capture_order = match retain {
        VmDiagnosticRetain::Oldest => VmDiagnosticOrder::OldestFirst,
        VmDiagnosticRetain::Newest => VmDiagnosticOrder::NewestFirst,
    };
    let reverse_after_truncation = capture_order != order;

    match kind {
        VmDiagnosticKind::Journal | VmDiagnosticKind::Boot => {
            let boot = query
                .boot
                .or_else(|| (kind == VmDiagnosticKind::Boot).then_some(0));
            let default_recent = kind == VmDiagnosticKind::Journal
                && query.since.is_none()
                && query.recent_seconds.is_none();
            let recent_seconds = query
                .recent_seconds
                .or_else(|| default_recent.then_some(15 * 60));
            let default_boot_severity = kind == VmDiagnosticKind::Boot && query.severity.is_none();
            let structured = query.event.is_some() || query.application_id.is_some();
            let mut command = if kind == VmDiagnosticKind::Journal {
                "sudo journalctl -t seeddesk --no-pager".to_owned()
            } else {
                "sudo journalctl --no-pager".to_owned()
            };
            command.push_str(if structured {
                " -o json"
            } else {
                " -o short-iso"
            });
            if let Some(boot) = boot {
                command.push_str(&format!(" -b {boot}"));
            }
            if let Some(since) = query.since.as_deref() {
                command.push_str(" --since=");
                command.push_str(&shell_quote(since));
            } else if default_recent {
                // Preserve the original journal view's fifteen-minute default
                // exactly; only its truncation edge changes.
                command.push_str(" --since=-15min");
            } else if let Some(seconds) = query.recent_seconds {
                command.push_str(&format!(" --since=-{seconds}s"));
            }
            if let Some(severity) = query.severity {
                command.push_str(" -p ");
                command.push_str(severity.journalctl());
            } else if default_boot_severity {
                // Preserve the original boot diagnostic's exact default
                // range. An explicit warning selector is the ordinary journal
                // threshold and includes every more urgent priority.
                command.push_str(" -p warning..alert");
            }
            if capture_order == VmDiagnosticOrder::NewestFirst {
                command.push_str(" --reverse");
            }
            if let Some(pid) = query.pid {
                command.push_str(&format!(" _PID={pid}"));
            }
            Ok(DiagnosticPlan {
                command,
                selection: json!({
                    "boot": boot,
                    "order": order.wire(),
                    "retain": retain.wire(),
                    "since": query.since.as_deref(),
                    "recent_seconds": recent_seconds,
                    "pid": query.pid,
                    "application_id": query.application_id.as_deref(),
                    "severity": query.severity.map(VmDiagnosticSeverity::wire),
                    "default_severity_range": default_boot_severity.then_some("warning_through_alert"),
                    "severity_source": (query.severity.is_some() || default_boot_severity)
                        .then_some("system_journal_priority"),
                    "event": query.event.as_deref(),
                    "structured_fields_parsed": structured,
                }),
                structured_journal: structured.then(|| StructuredJournalSelection {
                    event: query.event.clone(),
                    application_id: query.application_id.clone(),
                }),
                reverse_after_truncation,
                retained_edge: retain.wire(),
            })
        }
        VmDiagnosticKind::Coredumps => {
            let mut command = "sudo coredumpctl --no-pager --no-legend".to_owned();
            if let Some(since) = query.since.as_deref() {
                command.push_str(" --since=");
                command.push_str(&shell_quote(since));
            } else if let Some(seconds) = query.recent_seconds {
                command.push_str(&format!(" --since=-{seconds}s"));
            }
            if capture_order == VmDiagnosticOrder::NewestFirst {
                command.push_str(" --reverse");
            }
            command.push_str(" list");
            if let Some(pid) = query.pid {
                command.push_str(&format!(" COREDUMP_PID={pid}"));
            }
            Ok(DiagnosticPlan {
                command,
                selection: json!({
                    "order": order.wire(),
                    "retain": retain.wire(),
                    "since": query.since.as_deref(),
                    "recent_seconds": query.recent_seconds,
                    "pid": query.pid,
                }),
                structured_journal: None,
                reverse_after_truncation,
                retained_edge: retain.wire(),
            })
        }
        VmDiagnosticKind::Processes => {
            let scope = query.process_scope.unwrap_or(VmDiagnosticProcessScope::All);
            let mut command = format!(
                "sudo sh -c {} process-diagnostics",
                shell_quote(PROCESS_DIAGNOSTIC)
            );
            for argument in [
                query.pid.map_or_else(String::new, |pid| pid.to_string()),
                query.application_id.clone().unwrap_or_default(),
                scope.wire().to_owned(),
            ] {
                command.push(' ');
                command.push_str(&shell_quote(&argument));
            }
            Ok(DiagnosticPlan {
                command,
                selection: json!({
                    "pid": query.pid,
                    "application_id": query.application_id.as_deref(),
                    "process_scope": scope.wire(),
                    "application_membership_source": "exact_xdg_runtime_identity",
                    "scope_is_ownership_claim": false,
                }),
                structured_journal: None,
                reverse_after_truncation: false,
                retained_edge: "beginning",
            })
        }
    }
}

/// Select exact fields only after both the journal envelope and SeedDesk's
/// message have parsed as JSON. A prose line containing JSON-looking text is
/// not a structured event and therefore cannot accidentally match.
pub(in super::super) fn filter_structured_journal(
    output: &[u8],
    selection: &StructuredJournalSelection,
) -> String {
    let output = String::from_utf8_lossy(output);
    let mut selected = String::new();
    for line in output.lines() {
        let Some(message) = serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|envelope| envelope.get("MESSAGE")?.as_str().map(str::to_owned))
        else {
            continue;
        };
        let Some(fields) = serde_json::from_str::<Value>(&message)
            .ok()
            .and_then(|record| record.get("fields")?.as_object().cloned())
        else {
            continue;
        };
        if selection
            .event
            .as_deref()
            .is_some_and(|event| fields.get("event").and_then(Value::as_str) != Some(event))
            || selection
                .application_id
                .as_deref()
                .is_some_and(|application| {
                    fields.get("application_id").and_then(Value::as_str) != Some(application)
                })
        {
            continue;
        }
        selected.push_str(&message);
        selected.push('\n');
    }
    selected
}

/// Bound UTF-8 diagnostic content while retaining the declared edge. Unlike
/// the short prose helper, this adds no ellipsis outside the caller's byte
/// budget; explicit metadata carries the truncation fact.
pub(in super::super) fn bounded_diagnostic(text: &str, limit: usize) -> (String, bool) {
    if text.len() <= limit {
        return (text.to_owned(), false);
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    if text.as_bytes().get(end.saturating_sub(1)) != Some(&b'\n') {
        if let Some(newline) = text[..end].rfind('\n') {
            end = newline + 1;
        }
    }
    (text[..end].to_owned(), true)
}

pub(in super::super) fn reverse_diagnostic_lines(text: &str) -> String {
    let had_final_newline = text.ends_with('\n');
    let mut lines = text.lines().collect::<Vec<_>>();
    lines.reverse();
    let mut reversed = lines.join("\n");
    if had_final_newline && !reversed.is_empty() {
        reversed.push('\n');
    }
    reversed
}

pub(in super::super) fn guest_diagnostics(
    guest: &Guest,
    kind: VmDiagnosticKind,
    max_bytes: u32,
    query: &VmDiagnosticQuery,
) -> Result<VmPortalReply> {
    let plan = diagnostic_plan(kind, query)?;
    ensure!(
        (1..=MAX_DIAGNOSTIC_BYTES).contains(&max_bytes),
        "diagnostic max_bytes must be between 1 and {MAX_DIAGNOSTIC_BYTES}"
    );
    let captured = guest.ssh_diagnostic(&plan.command, GUEST_COMMAND_TIMEOUT)?;
    let source_capture_truncated = captured.stdout_truncated || captured.stderr_truncated;
    let output = captured.output;
    let limit = usize::try_from(max_bytes)?;
    let stdout = plan.structured_journal.as_ref().map_or_else(
        || String::from_utf8_lossy(&output.stdout).into_owned(),
        |selection| filter_structured_journal(&output.stdout, selection),
    );
    let stderr = (!output.stderr.is_empty()).then(|| {
        format!(
            "\n[stderr]\n{}",
            without_host_paths(&String::from_utf8_lossy(&output.stderr))
        )
    });
    let available_bytes = stdout.len() + stderr.as_ref().map_or(0, String::len);
    let stderr_bytes = stderr.as_ref().map_or(0, String::len);
    let stdout_limit = limit.saturating_sub(stderr_bytes.min(limit));
    let (mut content, stdout_truncated) = bounded_diagnostic(&stdout, stdout_limit);
    if plan.reverse_after_truncation {
        content = reverse_diagnostic_lines(&content);
    }
    if let Some(stderr) = stderr {
        let remaining = limit.saturating_sub(content.len());
        let (bounded_stderr, _) = bounded_diagnostic(&stderr, remaining);
        content.push_str(&bounded_stderr);
    }
    let truncated = source_capture_truncated || stdout_truncated || available_bytes > limit;
    let returned_bytes = content.len();
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!("Read bounded {} diagnostics from the guest.", kind.wire()),
        json!({
            "kind": kind.wire(),
            "content": content,
            "truncated": truncated,
            "truncation": {
                "occurred": truncated,
                "retained_edge": plan.retained_edge,
                "available_bytes": available_bytes,
                "available_bytes_complete": !source_capture_truncated,
                "returned_bytes": returned_bytes,
                "limit_bytes": limit,
                "source_capture_truncated": source_capture_truncated,
            },
            "selection": plan.selection,
            "status": output.status.code(),
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm_bridge::{
        VmDiagnosticKind, VmDiagnosticOrder, VmDiagnosticProcessScope, VmDiagnosticQuery,
        VmDiagnosticRetain, VmDiagnosticSeverity,
    };

    use serde_json::json;
    use std::process::Command;

    #[test]
    fn execution_reply_preserves_capture_and_decoding_truncation() {
        use std::os::unix::process::ExitStatusExt;
        let reply = |stdout: Vec<u8>, stderr: Vec<u8>, out_cut, err_cut, limit, status| {
            guest_exec_reply(
                CapturedCommandOutput {
                    output: std::process::Output {
                        status: std::process::ExitStatus::from_raw(status),
                        stdout,
                        stderr,
                    },
                    stdout_truncated: out_cut,
                    stderr_truncated: err_cut,
                },
                limit,
                true,
                17,
            )
        };
        for (out_cut, err_cut) in [(false, false), (true, false), (false, true), (true, true)] {
            let r = reply(
                vec![b'x'; 65536],
                vec![b'e'; 65536],
                out_cut,
                err_cut,
                65536,
                0,
            );
            assert_eq!(r.data["stdout_truncated"], out_cut);
            assert_eq!(r.data["stderr_truncated"], err_cut);
            assert_eq!(r.data["stdout"].as_str().unwrap().len(), 65536);
            assert_eq!(r.data["stderr"].as_str().unwrap().len(), 65536);
            assert_eq!(r.data["elapsed_ms"], 17);
            assert_eq!(r.data["root"], true);
            assert_eq!(r.data["success"], true);
        }
        let r = reply(b"abcdef".to_vec(), b"xy".to_vec(), false, false, 3, 7 << 8);
        assert_eq!(r.data["stdout"], "abc…");
        assert_eq!(r.data["stdout_truncated"], true);
        assert_eq!(r.data["stderr_truncated"], false);
        assert_eq!(r.data["status"], 7);
        assert_eq!(r.data["success"], false);
        let r = reply(Vec::new(), Vec::new(), false, false, 65536, 9);
        assert!(r.data["status"].is_null());
        assert!(r.summary.contains("after a signal"));
        assert_eq!(r.data["stdout"], "");
        assert_eq!(r.data["stderr_truncated"], false);
        let r = reply(vec![0xff, 0xff], vec![0xff, 0xff], false, false, 3, 0);
        assert_eq!(r.data["stdout"], "�…");
        assert_eq!(r.data["stderr"], "�…");
        assert_eq!(r.data["stdout_truncated"], true);
        assert_eq!(r.data["stderr_truncated"], true);
    }

    #[test]
    fn guest_execution_refuses_a_raised_lease_or_call_stop() {
        use crate::vm_controller::guest::test_support::{pointer_guest, qmp_test_directory};
        use std::sync::atomic::AtomicBool;
        let temporary = qmp_test_directory();
        let mut guest = pointer_guest(
            temporary.path(),
            temporary.path().join("qmp.sock"),
            crate::vm_lease::VmAuthority {
                epoch: 1,
                incarnation: 1,
            },
            false,
        );
        // Reap the stand-in even if the assertion fails.
        let errors = [(true, false), (false, true)].map(|(lease_stopped, call_stopped)| {
            let lease = AtomicBool::new(lease_stopped);
            let call = AtomicBool::new(call_stopped);
            let stop = VmRequestStop {
                lease: &lease,
                call: Some(&call),
                deadline: None,
            };
            guest_exec(&guest, "true", 1_000, 64, false, &stop)
        });
        let _ = guest.process.kill();
        let _ = guest.process.wait();
        for result in errors {
            let error = result.unwrap_err();
            assert!(
                format!("{error:#}").contains("the VM call was cancelled"),
                "{error:#}"
            );
        }
    }

    #[test]
    fn a_default_bounded_journal_keeps_the_new_failure_tail() {
        let plan = diagnostic_plan(VmDiagnosticKind::Journal, &VmDiagnosticQuery::default())
            .expect("the compatible journal query has a plan");
        assert!(plan.command.contains("--since=-15min"), "{}", plan.command);
        assert!(
            plan.command.contains("--reverse"),
            "the guest must send the newest edge before its transport ceiling"
        );
        assert!(plan.reverse_after_truncation);
        assert_eq!(plan.retained_edge, "newest");

        let journal = "new restart failure: no active session\nold startup two\nold startup one\n";
        let (content, truncated) = bounded_diagnostic(journal, 42);
        let content = reverse_diagnostic_lines(&content);
        assert!(truncated);
        assert!(
            content.contains("new restart failure"),
            "the decisive tail was lost: {content:?}"
        );
        assert!(
            !content.contains("old startup one"),
            "stale oldest entries were retained: {content:?}"
        );
        assert!(content.len() <= 42);
    }

    #[test]
    fn the_default_boot_view_keeps_its_compatible_selection() {
        let plan = diagnostic_plan(VmDiagnosticKind::Boot, &VmDiagnosticQuery::default())
            .expect("the compatible boot query has a plan");
        assert!(plan.command.contains(" -b 0"), "{}", plan.command);
        assert!(
            plan.command.contains(" -p warning..alert"),
            "{}",
            plan.command
        );
        assert_eq!(
            plan.selection["default_severity_range"],
            json!("warning_through_alert")
        );
    }

    #[test]
    fn diagnostic_plans_apply_selected_boot_time_priority_pid_and_structured_fields() {
        let query = VmDiagnosticQuery {
            boot: Some(-1),
            order: Some(VmDiagnosticOrder::NewestFirst),
            retain: Some(VmDiagnosticRetain::Oldest),
            since: Some("2026-08-21 18:00:00".to_owned()),
            pid: Some(4242),
            application_id: Some("notepad".to_owned()),
            severity: Some(VmDiagnosticSeverity::Error),
            event: Some("application_process_failed".to_owned()),
            ..VmDiagnosticQuery::default()
        };
        let plan = diagnostic_plan(VmDiagnosticKind::Journal, &query).unwrap();
        for expected in [
            "-b -1",
            "--since='2026-08-21 18:00:00'",
            "-p err",
            "_PID=4242",
        ] {
            assert!(
                plan.command.contains(expected),
                "{expected:?}: {}",
                plan.command
            );
        }
        let structured = plan
            .structured_journal
            .as_ref()
            .expect("structured selectors are retained for parsed filtering");
        assert_eq!(
            structured.event.as_deref(),
            Some("application_process_failed")
        );
        assert_eq!(structured.application_id.as_deref(), Some("notepad"));
        assert!(
            !plan.command.contains("ssh_key")
                && !plan.command.contains("known_hosts")
                && !plan.command.contains("qmp"),
            "host control details crossed into a guest diagnostic command"
        );
        assert!(
            !plan.command.contains("--reverse"),
            "the oldest retained edge must cross the transport first"
        );
        assert!(plan.reverse_after_truncation);
        assert_eq!(plan.retained_edge, "oldest");
        assert_eq!(
            plan.selection["severity_source"],
            json!("system_journal_priority")
        );
        assert_eq!(plan.selection["structured_fields_parsed"], json!(true));
    }

    #[test]
    fn focused_process_plan_uses_exact_runtime_identity_and_disclaims_ownership() {
        let query = VmDiagnosticQuery {
            application_id: Some("file-explorer".to_owned()),
            process_scope: Some(VmDiagnosticProcessScope::Seeddesk),
            ..VmDiagnosticQuery::default()
        };
        let plan = diagnostic_plan(VmDiagnosticKind::Processes, &query).unwrap();
        assert!(plan.command.contains("XDG_RUNTIME_DIR="));
        assert!(plan.command.ends_with("'' 'file-explorer' 'seeddesk'"));
        assert_eq!(plan.selection["application_id"], json!("file-explorer"));
        assert_eq!(plan.selection["scope_is_ownership_claim"], json!(false));
        assert_eq!(plan.retained_edge, "beginning");
    }

    #[test]
    fn structured_journal_filters_parse_fields_instead_of_matching_prose() {
        let query = VmDiagnosticQuery {
            application_id: Some("notepad".to_owned()),
            event: Some("application_process_failed".to_owned()),
            ..VmDiagnosticQuery::default()
        };
        let plan = diagnostic_plan(VmDiagnosticKind::Journal, &query).unwrap();
        let selection = plan.structured_journal.as_ref().unwrap();
        let wanted = json!({
            "timestamp": "now",
            "fields": {
                "event": "application_process_failed",
                "application_id": "notepad",
            }
        })
        .to_string();
        let wrong_application = json!({
            "fields": {
                "event": "application_process_failed",
                "application_id": "terminal",
            }
        })
        .to_string();
        let input = format!(
            "{}\n{}\n{}\n",
            json!({"MESSAGE": wanted}),
            json!({"MESSAGE": wrong_application}),
            json!({"MESSAGE": "prose with application_process_failed and notepad"}),
        );
        let filtered = filter_structured_journal(input.as_bytes(), selection);
        assert!(filtered.contains("application_process_failed"));
        assert!(filtered.contains("notepad"));
        assert!(!filtered.contains("terminal"));
        assert!(!filtered.contains("prose"));
        assert_eq!(filtered.lines().count(), 1);
    }

    #[test]
    fn diagnostic_byte_bounds_remain_exact_at_utf8_edges() {
        let (head, head_truncated) = bounded_diagnostic("abc€def", 5);
        assert!(head_truncated);
        assert_eq!(head, "abc");
        assert!(head.len() <= 5);
    }

    #[test]
    fn fixed_process_filter_is_a_valid_guest_program() {
        assert!(
            PROCESS_DIAGNOSTIC
                .contains("runtime=$({ tr '\\0' '\\n' <\"$directory/environ\"; } 2>/dev/null |"),
            "opening a vanished /proc environ entry must be inside the stderr-suppressed group"
        );
        let shell = Command::new("sh")
            .args(["-n", "-c", PROCESS_DIAGNOSTIC])
            .status()
            .expect("run the shell parser");
        assert!(
            shell.success(),
            "the process diagnostic is valid POSIX shell"
        );
    }
}

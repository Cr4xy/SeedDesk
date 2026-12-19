//! Safe-feed policy over the stable broker's generic provenance ledger.
use super::*;
use seeddesk_core::session_provenance::{Ledger, Moment, Session};

#[derive(Clone, Debug)]
pub(super) struct Coverage {
    pub start_unix_ms: Option<u64>,
    pub intervals: Vec<(u64, u64)>,
    pub incomplete: bool,
}

pub(super) struct Selection {
    pub sessions: Vec<Session>,
    pub coverage: Coverage,
}

/// The ledger has already been decoded and validated for its runtime layout.
/// All dependencies are supplied, so fixtures need no host processes or real
/// journal. A live process extends only its own exact birth identity.
pub(super) fn select(
    ledger: Option<&Ledger>,
    window: ResolvedDiagnosticWindow,
    now: Moment,
    live: Option<(&str, u32, u64)>,
) -> Selection {
    let mut selection = Selection {
        sessions: Vec::new(),
        coverage: Coverage {
            start_unix_ms: None,
            intervals: Vec::new(),
            incomplete: true,
        },
    };
    let Some(ledger) = ledger else {
        return selection;
    };
    let oldest = now
        .unix_ms
        .saturating_sub(seeddesk_core::session_provenance::RETENTION_MS);
    let mut incomplete_executables = false;
    for recorded in &ledger.sessions {
        if recorded.observed.unix_ms < oldest {
            continue;
        }
        let mut session = recorded.clone();
        if !session.ended
            && live.is_some_and(|(boot, pid, ticks)| {
                boot == session.boot_id
                    && pid == session.broker_pid
                    && ticks == session.broker_start_ticks
            })
            && now.monotonic_us >= session.observed.monotonic_us
        {
            session.observed = now;
        }
        let (wall_start, wall_end) = session.wall_bounds();
        selection.coverage.start_unix_ms = Some(
            selection
                .coverage
                .start_unix_ms
                .map_or(wall_start.max(oldest), |start| {
                    start.min(wall_start.max(oldest))
                }),
        );
        if wall_start > window.end_unix_ms || wall_end < window.start_unix_ms {
            continue;
        }
        incomplete_executables |= !session.executables_complete || session.login.is_none();
        selection.coverage.intervals.push((
            wall_start.max(window.start_unix_ms).max(oldest),
            wall_end.min(window.end_unix_ms),
        ));
        if session.login.is_some() {
            selection.sessions.push(session);
        }
    }
    selection.coverage.intervals.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::new();
    for (start, end) in selection.coverage.intervals.drain(..) {
        if start > end {
            continue;
        }
        if let Some(previous) = merged.last_mut().filter(|previous| start <= previous.1) {
            previous.1 = previous.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    selection.coverage.incomplete = incomplete_executables
        || merged
            .first()
            .is_none_or(|(start, _)| *start > window.start_unix_ms)
        || merged
            .last()
            .is_none_or(|(_, end)| *end < window.end_unix_ms)
        || merged.len() > 1;
    selection.coverage.intervals = merged;
    selection
}

fn mutator_executables(
    session: &Session,
) -> impl Iterator<Item = &seeddesk_core::session_provenance::Executable> {
    session
        .executables
        .iter()
        .filter(|exe| seeddesk_core::session_provenance::is_mutator_copy(Path::new(&exe.path)))
}

#[derive(Clone, Copy)]
pub(super) enum Source {
    Broker,
    Mutator,
}

pub(super) fn journal_arguments(
    session: &Session,
    source: Source,
    window: ResolvedDiagnosticWindow,
) -> Vec<String> {
    let mut args = vec![
        format!("_BOOT_ID={}", session.boot_id),
        "_TRANSPORT=journal".into(),
    ];
    match source {
        Source::Broker => {
            let login = session
                .login
                .as_ref()
                .expect("account broker coverage requires its login");
            // The ledger's decoder holds the login's account to the session's.
            args.extend([
                format!("_SYSTEMD_UNIT={}", login.unit),
                format!("_PID={}", session.broker_pid),
                format!("_UID={}", login.uid),
            ]);
        }
        Source::Mutator => {
            let login = session
                .login
                .as_ref()
                .expect("only query Mutator sessions with a recorded login");
            args.extend([
                format!("_SYSTEMD_UNIT={}", login.unit),
                format!("_UID={}", login.uid),
            ]);
            if let Some(invocation) = &login.invocation_id {
                args.push(format!("_SYSTEMD_INVOCATION_ID={invocation}"));
            }
            args.extend(mutator_executables(session).map(|exe| format!("_EXE={}", exe.path)));
            args.push(format!(
                "--grep=^({})( |$)",
                SAFE_MUTATOR_TIMING_EVENT_NAMES.join("|")
            ));
        }
    }
    if matches!(source, Source::Broker) {
        args.push(format!(
            "--grep=\"event\"[[:space:]]*:[[:space:]]*\"({})\"",
            seeddesk_core::diagnostics::SAFE_BROKER_EVENT_NAMES.join("|")
        ));
    }
    // Absolute bounds keep a multi-session collection anchored to one request.
    args.extend([
        format!(
            "--since=@{}.{:03}",
            window.start_unix_ms / 1000,
            window.start_unix_ms % 1000
        ),
        format!(
            "--until=@{}.{:03}",
            window.end_unix_ms / 1000,
            window.end_unix_ms % 1000
        ),
    ]);
    args.extend([
        "--output=json".into(),
        "--output-fields=MESSAGE,PRIORITY,_TRANSPORT,_BOOT_ID,_PID,_UID,_SYSTEMD_UNIT,_SYSTEMD_INVOCATION_ID,_EXE,__CURSOR,__REALTIME_TIMESTAMP,__MONOTONIC_TIMESTAMP".into(),
        "--case-sensitive=yes".into(),
        "--no-pager".into(),
    ]);
    args
}

/// Recheck the journal-owned fields, including a monotonic lifetime bound.
/// Neither the message nor an app-supplied SYSLOG_PID can grant provenance.
pub(super) fn authenticated(
    record: &Value,
    session: &Session,
    source: Source,
    window: ResolvedDiagnosticWindow,
) -> bool {
    let field = |name| record.get(name).and_then(Value::as_str);
    if field("_TRANSPORT") != Some("journal") || field("_BOOT_ID") != Some(session.boot_id.as_str())
    {
        return false;
    }
    let Some(monotonic) = field("__MONOTONIC_TIMESTAMP").and_then(|s| s.parse::<u64>().ok()) else {
        return false;
    };
    let Some(realtime) = field("__REALTIME_TIMESTAMP").and_then(|s| s.parse::<u64>().ok()) else {
        return false;
    };
    let millis = realtime / 1000;
    if monotonic < session.started.monotonic_us
        || monotonic > session.observed.monotonic_us
        || millis < window.start_unix_ms
        || millis > window.end_unix_ms
    {
        return false;
    }
    match source {
        Source::Broker => session.login.as_ref().is_some_and(|login| {
            field("_PID").and_then(|pid| pid.parse::<u32>().ok()) == Some(session.broker_pid)
                && session.account_uid.is_some()
                && field("_UID").and_then(|uid| uid.parse::<u32>().ok()) == session.account_uid
                && field("_SYSTEMD_UNIT") == Some(login.unit.as_str())
        }),
        Source::Mutator => session.login.as_ref().is_some_and(|login| {
            field("_UID").and_then(|uid| uid.parse::<u32>().ok()) == Some(login.uid)
                && field("_SYSTEMD_UNIT") == Some(login.unit.as_str())
                && login
                    .invocation_id
                    .as_deref()
                    .is_none_or(|invocation| field("_SYSTEMD_INVOCATION_ID") == Some(invocation))
                && mutator_executables(session).any(|exe| {
                    field("_EXE") == Some(exe.path.as_str())
                        && monotonic >= exe.observed.monotonic_us
                })
        }),
    }
}

/// One bounded stream across every session, keeping the newest records. The
/// projection retains its existing 2,048-event and 128-KiB envelope limits.
#[derive(Default)]
pub(super) struct Journal {
    lines: std::collections::BTreeMap<(u64, String), Vec<u8>>,
    bytes: usize,
    pub omitted: usize,
}

impl Journal {
    #[cfg(test)]
    pub fn append(
        &mut self,
        bytes: &[u8],
        session: &Session,
        source: Source,
        window: ResolvedDiagnosticWindow,
    ) {
        for line in bytes.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
            self.append_line(line, session, source, window);
        }
    }

    fn append_line(
        &mut self,
        line: &[u8],
        session: &Session,
        source: Source,
        window: ResolvedDiagnosticWindow,
    ) {
        let Some(record) =
            safe_journal_record(line).filter(|r| authenticated(r, session, source, window))
        else {
            self.omitted = self.omitted.saturating_add(1);
            return;
        };
        // Require journal-owned __CURSOR to deduplicate across overlapping session predicates.
        let Some(cursor) = record.get("__CURSOR").and_then(Value::as_str) else {
            self.omitted = self.omitted.saturating_add(1);
            return;
        };
        let key = (safe_journal_timestamp(&record), cursor.to_owned());
        if self.lines.contains_key(&key) {
            return;
        }
        self.bytes += line.len() + 1;
        self.lines.insert(key, line.to_vec());
        self.trim();
    }
    fn merge(&mut self, other: Journal) {
        self.omitted = self.omitted.saturating_add(other.omitted);
        for (key, line) in other.lines {
            if self.lines.contains_key(&key) {
                continue;
            }
            self.bytes += line.len() + 1;
            self.lines.insert(key, line);
            self.trim();
        }
    }
    fn trim(&mut self) {
        while self.bytes > DIAGNOSTIC_CAPTURE_MAX_BYTES {
            if let Some((_, line)) = self.lines.pop_first() {
                self.bytes -= line.len() + 1;
                self.omitted = self.omitted.saturating_add(1);
            }
        }
    }
    pub fn bytes(self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.bytes);
        for line in self.lines.into_values() {
            bytes.extend(line);
            bytes.push(b'\n');
        }
        bytes
    }
}

/// Drain every JSON line, retaining newest authenticated records. One oversized
/// line is discarded whole, including across chunks, without losing its tail as
/// a second record. Memory stays bounded even if journalctl prints megabytes.
struct JournalStream {
    journal: Journal,
    pending: Vec<u8>,
    oversized: bool,
    saw_bytes: bool,
    session: Session,
    source: Source,
    window: ResolvedDiagnosticWindow,
}

impl JournalStream {
    fn new(session: &Session, source: Source, window: ResolvedDiagnosticWindow) -> Self {
        Self {
            journal: Journal::default(),
            pending: Vec::new(),
            oversized: false,
            saw_bytes: false,
            session: session.clone(),
            source,
            window,
        }
    }
    fn append(&mut self, bytes: &[u8]) {
        self.saw_bytes |= !bytes.is_empty();
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            let ends = part.last() == Some(&b'\n');
            let content = if ends { &part[..part.len() - 1] } else { part };
            if !self.oversized {
                if self.pending.len().saturating_add(content.len()) > DIAGNOSTIC_CAPTURE_MAX_BYTES {
                    self.pending.clear();
                    self.oversized = true;
                } else {
                    self.pending.extend_from_slice(content);
                }
            }
            if ends {
                self.finish_line();
            }
        }
    }
    fn finish_line(&mut self) {
        if self.oversized {
            self.journal.omitted = self.journal.omitted.saturating_add(1);
        } else if !self.pending.is_empty() {
            self.journal
                .append_line(&self.pending, &self.session, self.source, self.window);
        }
        self.pending.clear();
        self.oversized = false;
    }
    fn finish(mut self) -> Journal {
        self.finish_line();
        self.journal
    }
}

fn capture_journal(
    session: &Session,
    source: Source,
    window: ResolvedDiagnosticWindow,
) -> Result<Journal> {
    let description = "read native SeedDesk session diagnostics";
    let (status, stream, stderr) = crate::workspace::streaming_command_stdout(
        Command::new("/usr/bin/journalctl").args(journal_arguments(session, source, window)),
        description,
        Duration::from_secs(3),
        JournalStream::new(session, source, window),
        JournalStream::append,
    )?;
    // journalctl --grep exits 1 for no matches; treat exit 1 with output or stderr as a failure.
    if !status.success() && !(status.code() == Some(1) && !stream.saw_bytes && stderr.is_empty()) {
        return Err(command_failure(
            description,
            &BoundedCommandOutput {
                status,
                stdout: Vec::new(),
                stderr,
            },
        ));
    }
    Ok(stream.finish())
}

fn live_session(now: &mut Moment, account: Option<&Ledger>) -> Option<(String, u32, u64)> {
    let boot = seeddesk_core::session_provenance::boot_id().ok()?;
    let pid = if let Some(ledger) = account {
        ledger
            .sessions
            .iter()
            .rev()
            .find(|session| session.boot_id == boot && !session.ended)?
            .broker_pid
    } else {
        seeddesk_main_pid().ok()?
    };
    let path = PathBuf::from(format!("/proc/{pid}"));
    let before = seeddesk_core::process_facts::reference(&path, pid).ok()??;
    *now = Moment::now();
    let after = seeddesk_core::process_facts::reference(&path, pid).ok()??;
    (before == after).then_some((boot, pid, before.start_ticks))
}

pub(super) fn capture(window_end: DiagnosticWindowEnd) -> Result<String> {
    // Account code outside a sandbox can alter this account ledger. It can
    // affect only which allowlisted SeedDesk entries this feed shows; neither
    // root authority nor raw journal access follows from ledger contents.
    let layout = seeddesk_core::locations::RuntimeLocations::from_session()?;
    let ledger = seeddesk_core::session_provenance::read_for_layout(&layout).ok();
    let mut now = Moment::now();
    let live = live_session(&mut now, ledger.as_ref());
    let window =
        ResolvedDiagnosticWindow::resolve(DIAGNOSTIC_SAFE_WINDOW_SECONDS, window_end, now.unix_ms);
    let selection = select(
        ledger.as_ref(),
        window,
        now,
        live.as_ref()
            .map(|(boot, pid, ticks)| (boot.as_str(), *pid, *ticks)),
    );
    let mut broker = Journal::default();
    let mut mutator = Journal::default();
    for session in &selection.sessions {
        broker.merge(capture_journal(session, Source::Broker, window)?);
        if session.login.is_some() && mutator_executables(session).next().is_some() {
            mutator.merge(capture_journal(session, Source::Mutator, window)?);
        }
    }
    let omitted = broker.omitted.saturating_add(mutator.omitted);
    super::safe_diagnostic_feed_with_coverage(
        &broker.bytes(),
        &mutator.bytes(),
        window,
        &selection.coverage,
        omitted,
    )
}

#[cfg(test)]
#[path = "safe_sessions_tests.rs"]
mod tests;

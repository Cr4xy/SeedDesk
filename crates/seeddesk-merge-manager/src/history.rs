use super::*;

/// What the shared allocation behind each retained line spends beside the
/// line itself: an `Arc`'s strong and weak counts.
const SHARED_LINE_HEADER_BYTES: usize = 2 * std::mem::size_of::<usize>();
const EVENT_RESPONSE_PREFIX: &[u8] = br#"{"response":"event","event":"#;
const EVENT_RESPONSE_SUFFIX: &[u8] = b"}";

/// Retained event held as its exact `events.jsonl` line in `Arc<str>` so subscribers replay without
/// copying. Storing encoded lines keeps memory budgeting accurate—a decoded phase change boxes two
/// phases and costs several times its line.
#[derive(Clone, Debug)]
pub(super) struct RecordedEvent {
    pub(super) event_id: u64,
    pub(super) line: Arc<str>,
}

impl RecordedEvent {
    pub(super) fn encode(event: &ManagerEvent) -> Result<Self> {
        Ok(Self {
            event_id: event.event_id,
            line: serde_json::to_string(event)
                .context("encode merge-manager event")?
                .into(),
        })
    }

    /// Write the protocol line a subscriber is sent for this event: byte for
    /// byte what encoding `ManagerResponse::Event` produces, without decoding
    /// the retained line only to encode it again.
    pub(super) fn write_response(&self, writer: &mut impl Write) -> Result<()> {
        let encoded = EVENT_RESPONSE_PREFIX.len() + self.line.len() + EVENT_RESPONSE_SUFFIX.len();
        if encoded > MAX_MERGE_MANAGER_MESSAGE_BYTES {
            bail!("merge-manager response exceeded its protocol limit");
        }
        writer.write_all(EVENT_RESPONSE_PREFIX)?;
        writer.write_all(self.line.as_bytes())?;
        writer.write_all(EVENT_RESPONSE_SUFFIX)?;
        writer.write_all(b"\n")?;
        Ok(())
    }
}

/// FIFO event history bounded only by memory bytes (never age), matching `events.jsonl`.
/// Reconnecting Merge Manager views replay all retained entries, so this budget defines how far
/// back a reopened window shows.
#[derive(Debug)]
pub(super) struct EventHistory {
    records: VecDeque<RecordedEvent>,
    /// The bytes of every retained line. Each record's slot and shared
    /// allocation header are charged beside it in [`Self::retained_bytes`].
    line_bytes: usize,
    budget: usize,
    /// How far the log may grow past the lines still retained before it is
    /// rewritten to hold only those.
    log_slack: u64,
    /// Byte size of `events.jsonl` including evicted lines, or `None` before the first write or
    /// after a partial/failed write. `None` forces the next write to rewrite the whole log rather
    /// than appending.
    log_bytes: Option<u64>,
    /// The reason the newest `Waiting` event gave since the last phase
    /// change, which is how the manager tells a restated diagnosis from a
    /// new one without reading its history back.
    waiting_reason: Option<String>,
}

impl Default for EventHistory {
    fn default() -> Self {
        Self::new(MAX_RETAINED_EVENT_BYTES, EVENT_LOG_COMPACTION_SLACK_BYTES)
    }
}

impl EventHistory {
    pub(super) fn new(budget: usize, log_slack: u64) -> Self {
        Self {
            records: VecDeque::new(),
            line_bytes: 0,
            budget,
            log_slack,
            log_bytes: None,
            waiting_reason: None,
        }
    }

    pub(super) fn load(path: &Path) -> Result<Self> {
        let mut history = Self::default();
        #[allow(clippy::disallowed_methods)]
        // host-open: the manager's own state folder, which every sandbox hides
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(history),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("open manager event log {}", path.display()))
            }
        };
        let line_limit = u64::try_from(MAX_MERGE_MANAGER_MESSAGE_BYTES + 1)?;
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        for number in 1_u64.. {
            line.clear();
            let read = (&mut reader)
                .take(line_limit)
                .read_until(b'\n', &mut line)
                .with_context(|| format!("read event-log line {number}"))?;
            if read == 0 {
                break;
            }
            let Some(encoded) = line.strip_suffix(b"\n") else {
                if u64::try_from(read)? == line_limit {
                    bail!("event-log line {number} exceeds the protocol limit");
                }
                // Ignore a truncated trailing line from a crashed append; the next rewrite drops
                // it.
                break;
            };
            let mut event: ManagerEvent = match serde_json::from_slice(encoded) {
                Ok(event) => event,
                // What an agent the manager ran itself did is no event any
                // manager records any more, so its history is let go.
                Err(_) if retired_repair_event_line(encoded) => continue,
                Err(error) => {
                    return Err(error).with_context(|| format!("decode event-log line {number}"))
                }
            };
            normalize_loaded_repair_decision_event(&mut event.kind);
            // Identifiers only ever advance, which is what lets a subscriber
            // find where it left off by bisection. A line that does not
            // advance them cannot be served in order, so it is not retained.
            if history
                .newest_id()
                .is_some_and(|newest| event.event_id <= newest)
            {
                continue;
            }
            history.push(RecordedEvent::encode(&event)?, &event.kind);
        }
        Ok(history)
    }

    /// Retain `record`, whose event is `kind`, letting the oldest records go
    /// until the history fits its budget again. The newest record always
    /// stays, so a subscriber is never told about an event it cannot read.
    pub(super) fn push(&mut self, record: RecordedEvent, kind: &ManagerEventKind) {
        match kind {
            ManagerEventKind::PhaseChanged { .. } => self.waiting_reason = None,
            ManagerEventKind::Waiting { reason } => self.waiting_reason = Some(reason.clone()),
            _ => {}
        }
        self.line_bytes = self.line_bytes.saturating_add(record.line.len());
        self.records.push_back(record);
        while self.records.len() > 1 && self.retained_bytes() > self.budget {
            if let Some(oldest) = self.records.pop_front() {
                self.line_bytes = self.line_bytes.saturating_sub(oldest.line.len());
            }
        }
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.records
            .capacity()
            .saturating_mul(std::mem::size_of::<RecordedEvent>())
            .saturating_add(self.records.len().saturating_mul(SHARED_LINE_HEADER_BYTES))
            .saturating_add(self.line_bytes)
    }

    fn retained_log_bytes(&self) -> u64 {
        u64::try_from(self.line_bytes.saturating_add(self.records.len())).unwrap_or(u64::MAX)
    }

    /// Persists the newest record to `path` via O(1) append. Evicted lines remain in the log until
    /// dead bytes reach `log_slack`, deferring full-log rewrites.
    pub(super) fn persist_newest(&mut self, path: &Path) -> Result<()> {
        let Some(newest) = self.records.back() else {
            return self.rewrite_log(path);
        };
        let appended = u64::try_from(newest.line.len())?.saturating_add(1);
        let Some(written) = self.log_bytes.take() else {
            return self.rewrite_log(path);
        };
        let grown = written.saturating_add(appended);
        if grown > self.retained_log_bytes().saturating_add(self.log_slack) {
            return self.rewrite_log(path);
        }
        let mut line = Vec::with_capacity(newest.line.len() + 1);
        line.extend_from_slice(newest.line.as_bytes());
        line.push(b'\n');
        #[allow(clippy::disallowed_methods)]
        // host-open: the manager's own state folder, which every sandbox hides
        let appended = OpenOptions::new()
            .append(true)
            .open(path)
            .and_then(|mut file| {
                file.write_all(&line)?;
                file.sync_data()
            });
        match appended {
            Ok(()) => {
                self.log_bytes = Some(grown);
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => self.rewrite_log(path),
            // What reached the log is unknown, so it stays unknown and the
            // next write replaces all of it.
            Err(error) => {
                Err(error).with_context(|| format!("append to event log {}", path.display()))
            }
        }
    }

    pub(super) fn rewrite_log(&mut self, path: &Path) -> Result<()> {
        self.log_bytes = None;
        let temporary = path.with_extension("tmp");
        #[allow(clippy::disallowed_methods)]
        // host-open: the manager's own state folder, which every sandbox hides
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .with_context(|| format!("open temporary event log {}", temporary.display()))?;
        let mut writer = BufWriter::new(file);
        for record in &self.records {
            writer.write_all(record.line.as_bytes())?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
        writer.get_ref().sync_all()?;
        fs::rename(&temporary, path)
            .with_context(|| format!("publish event log {}", path.display()))?;
        sync_parent(path)?;
        self.log_bytes = Some(self.retained_log_bytes());
        Ok(())
    }

    pub(super) fn after(&self, cursor: u64) -> Vec<RecordedEvent> {
        let start = self
            .records
            .partition_point(|record| record.event_id <= cursor);
        self.records.range(start..).cloned().collect()
    }

    pub(super) fn has_after(&self, cursor: u64) -> bool {
        self.newest_id().is_some_and(|newest| newest > cursor)
    }

    pub(super) fn oldest_id(&self) -> Option<u64> {
        self.records.front().map(|record| record.event_id)
    }

    pub(super) fn newest_id(&self) -> Option<u64> {
        self.records.back().map(|record| record.event_id)
    }

    pub(super) fn waiting_reason(&self) -> Option<&str> {
        self.waiting_reason.as_deref()
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.records.len()
    }

    #[cfg(test)]
    pub(super) fn iter(&self) -> impl DoubleEndedIterator<Item = ManagerEvent> + '_ {
        self.records.iter().map(|record| {
            serde_json::from_str(&record.line).expect("a retained event line decodes")
        })
    }

    #[cfg(test)]
    pub(super) fn get(&self, index: usize) -> Option<ManagerEvent> {
        self.iter().nth(index)
    }
}

/// Whether one retained event line records a repair the manager ran itself,
/// before every repair became the work of a Mutator chat: its agent's start,
/// end, guidance and refusals, or a phase only such a repair passed through.
pub(super) fn retired_repair_event_line(encoded: &[u8]) -> bool {
    const RETIRED_EVENTS: [&str; 5] = [
        "repair_required",
        "repair_agent_started",
        "repair_redirected",
        "repair_agent_finished",
        "repair_backend_unavailable",
    ];
    let Ok(line) = serde_json::from_slice::<serde_json::Value>(encoded) else {
        return false;
    };
    let kind = &line["kind"];
    match kind["event"].as_str() {
        Some(event) if RETIRED_EVENTS.contains(&event) => true,
        Some("phase_changed") => [&kind["from"], &kind["to"]].iter().any(|phase| {
            let name = phase["phase"].as_str();
            name.is_some_and(|name| RETIRED_REPAIR_PHASES.contains(&name))
                || (matches!(
                    name,
                    Some(
                        "awaiting_unexpected_repair_decision" | "awaiting_unexpected_stable_repair"
                    )
                ) && phase.get("repaired_oid").is_none())
        }),
        _ => false,
    }
}

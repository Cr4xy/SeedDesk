use super::*;

/// The published activity of one running child, marked finished as soon as
/// the run it belongs to leaves — by return, by error, or by supervision
/// giving up on it.
pub(super) struct ActivityRun {
    pub(super) publisher: ActivityPublisher,
}

impl ActivityRun {
    pub(super) fn child(&self) -> ChildActivity {
        ChildActivity {
            publisher: self.publisher.clone(),
        }
    }
}

impl Drop for ActivityRun {
    fn drop(&mut self) {
        self.publisher.finish();
    }
}

pub(super) struct ChildActivity {
    pub(super) publisher: ActivityPublisher,
}

#[derive(Clone)]
pub(super) struct ActivityPublisher {
    pub(super) state: Arc<Mutex<RuntimeState>>,
    pub(super) changed: Arc<Condvar>,
    pub(super) stream_id: String,
}

impl ActivityPublisher {
    /// Observational only: drops lines instead of blocking or failing child logging if the lock
    /// cannot be taken or a newer child replaced this stream.
    pub(super) fn publish(&self, lines: &[String]) {
        if lines.is_empty() {
            return;
        }
        let published = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let Some(stream) = state
                .activity
                .as_mut()
                .filter(|stream| stream.stream_id == self.stream_id)
            else {
                return;
            };
            let timestamp = unix_millis();
            let mut sequence = stream.lines.last().map_or(0, |line| line.sequence);
            let mut published = false;
            for text in lines {
                let text = activity_text(text);
                sequence = sequence.saturating_add(1);
                stream.lines.push(ActivityLine {
                    sequence,
                    timestamp_unix_ms: timestamp,
                    text,
                });
                published = true;
            }
            let excess = stream
                .lines
                .len()
                .saturating_sub(MAX_RETAINED_ACTIVITY_LINES);
            stream.lines.drain(..excess);
            published
        };
        if published {
            self.changed.notify_all();
        }
    }

    /// Record that this child has ended, so what it said stops being read as
    /// what something is still doing.
    pub(super) fn finish(&self) {
        let finished = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let Some(stream) = state
                .activity
                .as_mut()
                .filter(|stream| stream.stream_id == self.stream_id && !stream.finished)
            else {
                return;
            };
            stream.finished = true;
            true
        };
        if finished {
            self.changed.notify_all();
        }
    }
}

/// One line of a child's output as the manager publishes it: readable text,
/// cut to the bound the protocol carries.
pub(super) fn activity_text(value: &str) -> String {
    let mut characters = value
        .chars()
        .filter(|character| !character.is_control() || *character == '\n');
    let mut text = characters
        .by_ref()
        .take(MAX_ACTIVITY_LINE_CHARS)
        .collect::<String>();
    if characters.next().is_some() {
        text.push('…');
    }
    text
}

/// Splits child output on LF or CR so redrawn progress lines stream live, and publishes
/// unterminated lines once they exceed the bound rather than holding until EOF.
pub(super) struct ActivityLineReader {
    pub(super) publisher: ActivityPublisher,
    pub(super) pending: Vec<u8>,
}

impl ActivityLineReader {
    pub(super) fn new(publisher: ActivityPublisher) -> Self {
        Self {
            publisher,
            pending: Vec::new(),
        }
    }

    pub(super) fn push(&mut self, bytes: &[u8]) {
        let mut lines = Vec::new();
        for byte in bytes {
            if *byte == b'\n' || *byte == b'\r' {
                self.take_pending(&mut lines);
            } else {
                self.pending.push(*byte);
                if self.pending.len() >= MAX_ACTIVITY_LINE_BYTES {
                    self.take_pending(&mut lines);
                }
            }
        }
        self.publisher.publish(&lines);
    }

    pub(super) fn flush(&mut self) {
        let mut lines = Vec::new();
        self.take_pending(&mut lines);
        self.publisher.publish(&lines);
    }

    pub(super) fn take_pending(&mut self, lines: &mut Vec<String>) {
        if self.pending.is_empty() {
            return;
        }
        let line = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        let text = line.trim_end();
        if !text.trim().is_empty() {
            lines.push(text.to_owned());
        }
    }
}

pub(super) fn join_log_threads(handles: Vec<thread::JoinHandle<Result<()>>>) -> Result<()> {
    let mut failures = Vec::new();
    for handle in handles {
        match handle.join() {
            Ok(Ok(())) => {}
            Ok(Err(error)) => failures.push(format!("{error:#}")),
            Err(_) => failures.push("bounded child log reader panicked".to_owned()),
        }
    }
    if !failures.is_empty() {
        bail!("bounded child log readers failed: {}", failures.join("; "));
    }
    Ok(())
}

pub(super) fn require_git_success(output: &GitOutput, description: &str) -> Result<()> {
    if !output.status.success() {
        bail!("{description}: {}", summarize_git_output(output));
    }
    Ok(())
}

pub(super) fn summarize_git_output(output: &GitOutput) -> String {
    summarize_labeled_output("Git", output)
}

pub(super) fn summarize_controller_output(output: &GitOutput) -> String {
    summarize_labeled_output("controller", output)
}

pub(super) fn summarize_labeled_output(program: &str, output: &GitOutput) -> String {
    let detail = if output.stderr.trim().is_empty() {
        output.stdout.trim()
    } else {
        output.stderr.trim()
    };
    if detail.is_empty() {
        format!("{program} exited with {}", output.status)
    } else {
        format!(
            "{program} exited with {}: {}",
            output.status,
            bounded(detail)
        )
    }
}

pub(super) fn bounded_output(bytes: &[u8]) -> String {
    let end = bytes.len().min(MAX_DIAGNOSTIC_BYTES);
    let mut result = String::from_utf8_lossy(&bytes[..end]).into_owned();
    if bytes.len() > end {
        result.push_str("\n… output truncated …");
    }
    result
}

//! Keep framed test failure excerpts independently of ordinary gate output.
//! The Python job gate emits these human-readable blocks while a job runs and
//! at failure. They are evidence, never a verdict or a reason to stop a job.

use std::collections::VecDeque;

const BEGIN: &[u8] = b"Failed test diagnostic: ";
const END: &[u8] = b"End of failed test diagnostic.";
const MAKE_BEGIN: &[u8] = b"Failed test diagnostic: failing make step: ";
const EMPTY_BEGIN: &[u8] = b"Failed test diagnostic: empty Rust test selection";
pub const FAILURE_DIAGNOSTIC_BYTES: usize = 8 * 1024;
/// Verdict/merge instructions, the small ordinary tail, and failure excerpts.
pub const RECORDED_GATE_OUTCOME_BYTES: usize = 2400 + FAILURE_DIAGNOSTIC_BYTES;
const TRUNCATED: &str =
    "[Failed-test diagnostics truncated; read the complete gate output log for remaining evidence.]\n";

fn push_ordinary(ordinary_tail: &mut VecDeque<u8>, bytes: &[u8]) {
    ordinary_tail.extend(bytes);
    ordinary_tail.drain(..ordinary_tail.len().saturating_sub(32 * 1024));
}

#[derive(Debug, Default)]
struct Stream {
    line: Vec<u8>,
    oversized_line: bool,
    block: Vec<u8>,
}

#[derive(Debug, Default)]
pub struct BuildOutput {
    pub tail: VecDeque<u8>,
    ordinary_tail: VecDeque<u8>,
    pub(super) source_receipts: super::focused_source::Receipts,
    streams: [Stream; 2],
    blocks: Vec<Vec<u8>>,
    truncated: bool,
}

impl BuildOutput {
    pub fn retain(&mut self, stream: usize, bytes: &[u8]) {
        self.tail.extend(bytes);
        self.tail.drain(..self.tail.len().saturating_sub(32 * 1024));
        // stdout and stderr have independent partial lines: concurrent pumps
        // may deliver arbitrarily split chunks of either stream.
        for byte in bytes {
            let current = &mut self.streams[stream];
            if *byte != b'\n' {
                if current.line.len() < 32 * 1024 {
                    current.line.push(*byte);
                } else {
                    current.oversized_line = true;
                }
                continue;
            }
            let line = std::mem::take(&mut current.line);
            let oversized = std::mem::take(&mut current.oversized_line);
            if !oversized {
                self.source_receipts.retain(&line);
            } else if line.starts_with(b"SEEDDESK_FOCUSED_SOURCE ") {
                self.source_receipts
                    .retain(b"SEEDDESK_FOCUSED_SOURCE_UNAVAILABLE");
            }
            if line.starts_with(BEGIN) && !oversized {
                if !current.block.is_empty() {
                    let abandoned = std::mem::take(&mut current.block);
                    push_ordinary(&mut self.ordinary_tail, &abandoned);
                }
                current.block = line;
                current.block.push(b'\n');
            } else if !current.block.is_empty() {
                if oversized || current.block.len() + line.len() + 1 > FAILURE_DIAGNOSTIC_BYTES {
                    let abandoned = std::mem::take(&mut current.block);
                    push_ordinary(&mut self.ordinary_tail, &abandoned);
                    push_ordinary(&mut self.ordinary_tail, &line);
                    push_ordinary(&mut self.ordinary_tail, b"\n");
                    self.truncated = true;
                } else if line == END {
                    let block = std::mem::take(&mut current.block);
                    self.keep(block);
                } else if line.starts_with(b"    ") || line.starts_with(b"Complete test log: ") {
                    current.block.extend(line);
                    current.block.push(b'\n');
                } else {
                    // An interrupted or malformed frame grants no evidence,
                    // while its non-framed text stays in the ordinary wake tail.
                    let abandoned = std::mem::take(&mut current.block);
                    push_ordinary(&mut self.ordinary_tail, &abandoned);
                    push_ordinary(&mut self.ordinary_tail, &line);
                    push_ordinary(&mut self.ordinary_tail, b"\n");
                }
            } else if line.starts_with(b"[diagnostics truncated;") {
                self.truncated = true;
            } else {
                push_ordinary(&mut self.ordinary_tail, &line);
                push_ordinary(&mut self.ordinary_tail, b"\n");
            }
        }
    }

    fn block_job_suffix(block: &[u8]) -> Option<&[u8]> {
        let header = block.split(|byte| *byte == b'\n').next()?;
        let start = header.iter().rposition(|byte| *byte == b'[')?;
        header.ends_with(b"]").then_some(&header[start..])
    }

    fn keep(&mut self, block: Vec<u8>) {
        let block = String::from_utf8_lossy(&block).into_owned().into_bytes();
        let header = block.split(|byte| *byte == b'\n').next();
        let is_make = block.starts_with(MAKE_BEGIN);
        let job_suffix = is_make.then(|| Self::block_job_suffix(&block)).flatten();
        let previous = self.blocks.iter().position(|old| {
            old.split(|byte| *byte == b'\n').next() == header
                || (is_make
                    && old.starts_with(MAKE_BEGIN)
                    && job_suffix.is_some()
                    && Self::block_job_suffix(old) == job_suffix)
        });
        let used: usize = self.blocks.iter().map(Vec::len).sum();
        let replaced = previous.map_or(0, |index| self.blocks[index].len());
        if used - replaced + block.len() + TRUNCATED.len() <= FAILURE_DIAGNOSTIC_BYTES {
            if let Some(index) = previous {
                self.blocks[index] = block;
            } else {
                self.blocks.push(block);
            }
            return;
        }
        if is_make && block.len() + TRUNCATED.len() <= FAILURE_DIAGNOSTIC_BYTES {
            if let Some(index) = previous {
                self.blocks.remove(index);
            }
            // Keep the last failing make step even when earlier Cargo errors
            // already filled the diagnostic budget, dropping empty selections
            // first and trailing non-make excerpts next.
            while self.blocks.iter().map(Vec::len).sum::<usize>() + block.len() + TRUNCATED.len()
                > FAILURE_DIAGNOSTIC_BYTES
            {
                let victim = self
                    .blocks
                    .iter()
                    .rposition(|old| old.starts_with(EMPTY_BEGIN))
                    .or_else(|| {
                        self.blocks
                            .iter()
                            .rposition(|old| !old.starts_with(MAKE_BEGIN))
                    });
                let Some(index) = victim else {
                    break;
                };
                self.blocks.remove(index);
            }
            if self.blocks.iter().map(Vec::len).sum::<usize>() + block.len() + TRUNCATED.len()
                <= FAILURE_DIAGNOSTIC_BYTES
            {
                self.blocks.push(block);
            }
            self.truncated = true;
            return;
        }
        self.truncated = true;
    }

    /// Recent non-diagnostic output for completion wakes, omitting framed
    /// `Failed test diagnostic:` blocks that `diagnostics()` already carries.
    pub fn ordinary_tail(&self, limit: usize) -> String {
        let mut combined = self.ordinary_tail.clone();
        for stream in &self.streams {
            if stream.block.is_empty() && !stream.line.is_empty() {
                push_ordinary(&mut combined, &stream.line);
            }
        }
        let clipped = combined.len() > limit;
        let mut bytes: Vec<u8> = combined
            .iter()
            .skip(combined.len().saturating_sub(limit))
            .copied()
            .collect();
        if clipped {
            if let Some(newline) = bytes.iter().position(|byte| *byte == b'\n') {
                if newline + 1 < bytes.len() {
                    bytes.drain(..=newline);
                }
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    pub fn clear_diagnostics(&mut self) {
        self.blocks.clear();
        self.truncated = false;
        for stream in &mut self.streams {
            stream.block.clear();
        }
    }

    pub fn diagnostics(&self) -> String {
        let mut text = String::new();
        for block in &self.blocks {
            text.push_str(&String::from_utf8_lossy(block));
        }
        if self.truncated {
            text.push_str(TRUNCATED);
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(name: &str, detail: &str) -> String {
        format!("Failed test diagnostic: {name} [fixture-job]\nComplete test log: /fixture/output.log\n    {detail}\nEnd of failed test diagnostic.\n")
    }

    #[test]
    fn failures_survive_split_streams_later_successes_and_updated_excerpts() {
        let mut output = BuildOutput::default();
        let first = block("first", "panicked at fixture.rs:12:3: launch refused");
        for chunk in first.as_bytes().chunks(7) {
            output.retain(0, chunk);
            output.retain(1, b"noise on stderr\n");
        }
        output.retain(
            0,
            block("second", "AssertionError: the menu did not open").as_bytes(),
        );
        output.retain(
            0,
            block(
                "first",
                "panicked at fixture.rs:12:3: launch refused; left [] right [1]",
            )
            .as_bytes(),
        );
        output.retain(0, "test successful ... ok\n".repeat(10_000).as_bytes());
        let diagnostics = output.diagnostics();
        assert!(diagnostics.contains("fixture.rs:12:3: launch refused; left [] right [1]"));
        assert!(diagnostics.contains("AssertionError: the menu did not open"));
        assert_eq!(
            diagnostics.matches("Failed test diagnostic: first").count(),
            1
        );
        assert!(!diagnostics.contains("successful"));
        assert!(output.tail.len() <= 32 * 1024);
    }

    #[test]
    fn overflowing_and_incomplete_frames_are_explicit_and_bounded() {
        let mut output = BuildOutput::default();
        output.retain(0, block("first", "the original cause").as_bytes());
        for number in 0..100 {
            output.retain(
                0,
                block(&format!("failure-{number}"), &"x".repeat(1000)).as_bytes(),
            );
        }
        output.retain(0, b"Failed test diagnostic: incomplete\n    unfinished");
        output.retain(1, "y".repeat(100_000).as_bytes());
        let diagnostics = output.diagnostics();
        assert!(diagnostics.contains("the original cause"));
        assert!(diagnostics.contains("diagnostics truncated"));
        assert!(!diagnostics.contains("incomplete"));
        assert!(diagnostics.len() <= FAILURE_DIAGNOSTIC_BYTES);
        assert!(output.streams[1].line.len() <= 32 * 1024);
    }

    #[test]
    fn clear_diagnostics_drops_prior_blocks_and_truncation_while_keeping_tail() {
        let mut output = BuildOutput::default();
        output.retain(0, block("pre-merge", "stale pre-merge failure").as_bytes());
        output.retain(0, b"[diagnostics truncated; read log]\n");
        assert!(!output.diagnostics().is_empty());
        output.clear_diagnostics();
        assert!(output.diagnostics().is_empty());
        assert!(!output.tail.is_empty());
    }

    #[test]
    fn last_failing_make_step_survives_full_budget_and_frames_do_not_repeat_in_ordinary_tail() {
        let mut output = BuildOutput::default();
        output.retain(
            0,
            b"10 surfaces still draw an Original-only colour under the probe theme; see /fixture/probe/original-colours.txt\n\
              make: *** [scripts/account.mk:500: style-gallery] Error 1\n",
        );
        for number in 0..15 {
            output.retain(
                0,
                block(&format!("rustc E0425: missing-{number}"), &"x".repeat(800)).as_bytes(),
            );
        }
        output.retain(
            0,
            block(
                "empty Rust test selection (no tests executed)",
                "Empty target: --test proxy_https",
            )
            .as_bytes(),
        );
        output.retain(
            0,
            block(
                "failing make step: [scripts/account.mk:500: style-gallery] Error 1",
                "see /fixture/probe/original-colours.txt",
            )
            .as_bytes(),
        );
        output.retain(
            0,
            b"Kept 2 failure excerpts above in focused's complete log (4096 bytes). The log is kept at /fixture/req-1-focused.log.\n",
        );
        let diagnostics = output.diagnostics();
        assert!(diagnostics.contains("failing make step: [scripts/account.mk:500: style-gallery]"));
        assert!(diagnostics.contains("/fixture/probe/original-colours.txt"));
        assert!(diagnostics.contains("diagnostics truncated"));
        assert!(diagnostics.len() <= FAILURE_DIAGNOSTIC_BYTES);

        let ordinary = output.ordinary_tail(900);
        assert!(ordinary.contains("/fixture/probe/original-colours.txt"));
        assert!(ordinary.contains("Kept 2 failure excerpts above"));
        assert!(!ordinary.contains("Failed test diagnostic:"));
        assert!(!ordinary.contains("End of failed test diagnostic."));
    }
}

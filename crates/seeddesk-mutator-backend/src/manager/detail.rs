use super::limits::{
    MANAGER_DETAIL_LINE_BYTES, MANAGER_DETAIL_LINE_LIMIT, MANAGER_DETAIL_RETAINED_BYTES,
    MANAGER_LOG_READ_BYTES,
};
#[cfg(any(test, feature = "test-support"))]
use super::model::ManagerChild;
use anyhow::{bail, Context, Result};
use std::{
    collections::VecDeque,
    fs::OpenOptions,
    io::{self, Read, Seek},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

#[cfg(any(test, feature = "test-support"))]
pub fn manager_child_text(child: &ManagerChild) -> Result<Vec<String>> {
    let mut lines = ManagerDetailBuilder::new()?;
    match read_manager_log(&child.output_path) {
        Ok(child_lines) if !child_lines.is_empty() => {
            for line in child_lines {
                lines.push(&line)?;
            }
        }
        outcome => {
            match outcome {
                Ok(_) => lines.push(&format!(
                    "{} is still empty; what this window has been sent of the run follows.",
                    child.output_path.display()
                ))?,
                Err(error) => lines.push(&format!(
                    "The complete log could not be read ({error:#}); what this window has been sent of the run follows."
                ))?,
            }
            for (_, line) in &child.lines {
                lines.push(line)?;
            }
        }
    }
    lines.finish()
}

pub struct ManagerDetailBuilder {
    pub lines: VecDeque<String>,
    bytes: usize,
    pub omitted: usize,
}

impl ManagerDetailBuilder {
    pub fn new() -> Result<Self> {
        let mut lines = VecDeque::new();
        lines
            .try_reserve(MANAGER_DETAIL_LINE_LIMIT.min(128))
            .context("reserve manager detail line table")?;
        Ok(Self {
            lines,
            bytes: 0,
            omitted: 0,
        })
    }

    pub fn from_existing(existing: &[String]) -> Result<Self> {
        let mut builder = Self::new()?;
        for line in existing {
            builder.push(line)?;
        }
        Ok(builder)
    }

    pub fn push(&mut self, line: &str) -> Result<()> {
        let line = try_bounded_manager_detail_line(line)?;
        self.bytes = self.bytes.saturating_add(line.len());
        self.lines
            .try_reserve(1)
            .context("reserve manager detail line")?;
        self.lines.push_back(line);
        while self.lines.len() > MANAGER_DETAIL_LINE_LIMIT
            || self.bytes > MANAGER_DETAIL_RETAINED_BYTES
        {
            let Some(removed) = self.lines.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(removed.len());
            self.omitted = self.omitted.saturating_add(1);
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<Vec<String>> {
        if self.omitted > 0 {
            let notice = format!(
                "… {} earlier bounded detail line(s) are not retained …",
                self.omitted
            );
            self.push(&notice)?;
            // The notice belongs at the beginning, not at the newest end.
            let notice = self
                .lines
                .pop_back()
                .context("manager detail notice vanished")?;
            self.lines.push_front(notice);
        }
        let mut lines = Vec::new();
        lines
            .try_reserve_exact(self.lines.len())
            .context("reserve final manager detail line table")?;
        lines.extend(self.lines);
        Ok(lines)
    }
}

pub fn try_bounded_manager_detail_line(line: &str) -> Result<String> {
    let mut end = line.len().min(MANAGER_DETAIL_LINE_BYTES);
    let truncated = line.len() > MANAGER_DETAIL_LINE_BYTES;
    if truncated {
        end = MANAGER_DETAIL_LINE_BYTES.saturating_sub(16);
        while !line.is_char_boundary(end) {
            end = end.saturating_sub(1);
        }
    }
    let suffix = if truncated { " [truncated]" } else { "" };
    let mut bounded = String::new();
    bounded
        .try_reserve_exact(end.saturating_add(suffix.len()))
        .context("reserve bounded manager detail line")?;
    bounded.push_str(&line[..end]);
    bounded.push_str(suffix);
    Ok(bounded)
}

/// Reads up to `MANAGER_LOG_READ_BYTES` from the end of a child's log (the manager truncates the
/// middle above 16 MB), prepending a notice of skipped bytes since tail output matters most.
pub fn read_manager_log(path: &Path) -> Result<Vec<String>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("measure {}", path.display()))?;
    if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
        bail!("{} is not a regular log owned by this user", path.display());
    }
    let length = metadata.len();
    let skipped = length.saturating_sub(MANAGER_LOG_READ_BYTES);
    if skipped > 0 {
        file.seek(io::SeekFrom::Start(skipped))
            .with_context(|| format!("seek {}", path.display()))?;
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(
            usize::try_from(length.min(MANAGER_LOG_READ_BYTES))
                .context("manager log length does not fit this process")?,
        )
        .context("reserve bounded manager log bytes")?;
    file.take(MANAGER_LOG_READ_BYTES)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read {}", path.display()))?;
    // A child writes whatever bytes it likes; a log that is not text is still
    // worth reading everything readable of.
    let text = String::from_utf8_lossy(&bytes);
    let mut source = text.lines();
    if skipped > 0 {
        // Reading from a byte offset lands mid-line; that partial line is not
        // one the child ever printed.
        source.next();
    }
    let mut retained = VecDeque::new();
    let mut retained_bytes = 0_usize;
    let mut omitted = 0_usize;
    let body_line_limit = MANAGER_DETAIL_LINE_LIMIT.saturating_sub(2).max(1);
    let body_byte_limit = MANAGER_DETAIL_RETAINED_BYTES.saturating_sub(2048);
    retained
        .try_reserve(body_line_limit.min(128))
        .context("reserve manager log line table")?;
    for line in source {
        let line = try_bounded_manager_detail_line(line)?;
        retained_bytes = retained_bytes.saturating_add(line.len());
        retained
            .try_reserve(1)
            .context("grow manager log line table")?;
        retained.push_back(line);
        while retained.len() > body_line_limit || retained_bytes > body_byte_limit {
            let Some(removed) = retained.pop_front() else {
                break;
            };
            retained_bytes = retained_bytes.saturating_sub(removed.len());
            omitted = omitted.saturating_add(1);
        }
    }
    let mut lines = Vec::new();
    lines
        .try_reserve_exact(retained.len().saturating_add(2))
        .context("reserve final manager log lines")?;
    if skipped > 0 {
        lines.push(format!(
            "… {skipped} earlier byte(s) of {} are not shown; read the file for the whole run …",
            path.display()
        ));
    }
    if omitted > 0 {
        lines.push(format!(
            "… {omitted} earlier line(s) in the bounded tail are not shown …"
        ));
    }
    lines.extend(retained);
    Ok(lines)
}

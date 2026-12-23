//! What the status line says while a copy, or a move that copies, runs: how much of it is done,
//! which entry it is at and how fast it goes. Time left is never guessed at.

use super::{ui, App};
use crate::files;
use crate::worker::{Transfer, TransferPhase};
use std::time::{Duration, Instant};

/// A smoothed speed: an exponential moving average over the reports of one
/// transfer, weighted by how long each stretch took.
#[derive(Debug, Default)]
pub(super) struct Throughput {
    began: Option<(Instant, u64)>,
    last: Option<(Instant, u64)>,
    average: f64,
}

impl Throughput {
    /// How far back the average remembers.
    const MEMORY: f64 = 3.0;
    /// Shorter stretches wait to be counted together.
    const STRETCH: Duration = Duration::from_millis(200);
    /// A speed is shown only once both have gone by.
    const SHOWN_AFTER: Duration = Duration::from_secs(1);
    const SHOWN_FROM: u64 = 1_000_000;
    /// A transfer that has not been heard from for this long, as while a
    /// slow stick flushes, has no speed to show.
    const SILENT: Duration = Duration::from_secs(3);

    /// The operation has been through `worked` bytes at `now`.
    fn heard(&mut self, now: Instant, worked: u64) {
        let Some((since, before)) = self.last else {
            self.began = Some((now, worked));
            self.last = Some((now, worked));
            return;
        };
        let stretch = now.saturating_duration_since(since);
        if stretch < Self::STRETCH {
            return;
        }
        let seconds = stretch.as_secs_f64();
        let keep = (-seconds / Self::MEMORY).exp();
        let speed = worked.saturating_sub(before) as f64 / seconds;
        self.average = self.average * keep + speed * (1.0 - keep);
        self.last = Some((now, worked));
    }

    /// Bytes a second, once enough was heard for the number to mean
    /// something.
    fn shown(&self, now: Instant) -> Option<u64> {
        let (began, first) = self.began?;
        let (heard, worked) = self.last?;
        let lasted = heard.saturating_duration_since(began);
        if lasted < Self::SHOWN_AFTER
            || worked.saturating_sub(first) < Self::SHOWN_FROM
            || now.saturating_duration_since(heard) >= Self::SILENT
        {
            return None;
        }
        // The average starts at nothing; dividing by the weight it has
        // gathered keeps its first seconds from reading too low.
        let gathered = 1.0 - (-lasted.as_secs_f64() / Self::MEMORY).exp();
        Some((self.average / gathered) as u64).filter(|speed| *speed > 0)
    }

    /// When a speed now shown stops being true if nothing more is heard.
    fn silent_at(&self, now: Instant) -> Option<Instant> {
        self.shown(now)?;
        self.last.map(|(heard, _)| heard + Self::SILENT)
    }
}

/// The transfer the status line is about.
#[derive(Debug, Default)]
pub(super) struct TransferShown {
    state: Option<Transfer>,
    throughput: Throughput,
}

impl TransferShown {
    /// The transfer waited for an answer: what was measured before says nothing about now.
    pub(super) fn paused(&mut self) {
        self.throughput = Throughput::default();
    }
}

impl App {
    pub(super) fn transfer_progressed(&mut self, transfer: Transfer) {
        if self.busy.is_none() || self.transfer_cancel_requested {
            return;
        }
        // With nothing known about the whole, the count of finished items
        // keeps the meter; it is never taken away again.
        if let Some(percent) = transfer.percent() {
            self.busy_progress = Some(percent);
        }
        let now = self.control_now();
        self.transfer_shown.throughput.heard(now, transfer.worked());
        self.transfer_shown.state = Some(transfer);
        self.word_transfer(now);
    }

    /// The entry the running transfer is at, for the end of the line, where
    /// a long name takes nothing else away.
    pub fn transfer_entry(&self) -> Option<&str> {
        self.busy.as_ref()?;
        self.transfer_shown.state.as_ref()?.name.as_deref()
    }

    pub(super) fn word_transfer(&mut self, now: Instant) {
        let Some(transfer) = &self.transfer_shown.state else {
            return;
        };
        // While items are still being measured, or hold no bytes at all, what
        // the operation said as it started stays.
        if transfer.bytes_total.unwrap_or(transfer.bytes) == 0 {
            return;
        }
        let done = files::format_size(transfer.done());
        let written = transfer.bytes_total == Some(transfer.bytes);
        let words = if written && transfer.phase == TransferPhase::Copying {
            ui::format(
                "Copying… {size} written; waiting for filesystem confirmation.",
                &[("size", &done)],
            )
        } else {
            let amount = match transfer.bytes_total {
                Some(total) => ui::format(
                    "transfer.amount",
                    &[("done", &done), ("total", &files::format_size(total))],
                ),
                None => done,
            };
            let mut words = ui::format(
                match transfer.phase {
                    TransferPhase::Copying => "transfer.copying",
                    TransferPhase::CopyingToMove => "transfer.moving",
                    TransferPhase::Verifying => "transfer.verifying",
                },
                &[("amount", &amount)],
            );
            if let Some(speed) = self.transfer_shown.throughput.shown(now) {
                words.push_str(" · ");
                words.push_str(&ui::format(
                    "transfer.speed",
                    &[("size", &files::format_size(speed))],
                ));
            }
            words
        };
        self.set_busy_owned(words);
    }

    pub(super) fn transfer_wait(&self, now: Instant) -> Option<Duration> {
        self.transfer_shown
            .throughput
            .silent_at(now)
            .map(|at| at.saturating_duration_since(now))
    }

    /// Take a speed nothing confirms any more off the line.
    pub(super) fn expire_transfer(&mut self, now: Instant) -> bool {
        if self.busy.is_none() || self.transfer_cancel_requested {
            return false;
        }
        let before = self.busy.clone();
        self.word_transfer(now);
        self.busy != before
    }
}

#[cfg(test)]
#[path = "transfer_flow_tests.rs"]
mod tests;

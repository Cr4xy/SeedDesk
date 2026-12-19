//! Admission and execution of explicitly approved copy-and-Trash moves.

use super::{failed_presented, finish_history_outcome, share_of, ByteProgress, Event, LocalEvents};
use crate::app::{Outcome, Request};
use crate::explorer_locale as ui;
use crate::files;
use crate::recovery::{Batch, History};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Read-only preflight for existing move requests. Nothing is moved before
/// the copy-and-Trash question has been answered.
pub(super) fn question(request: &Request) -> Result<Option<Event>, String> {
    let (from, into) = match request {
        Request::Move { from, into } => (vec![from.clone()], into),
        Request::MoveMany { from, into } => (from.clone(), into),
        _ => return Ok(None),
    };
    if !crate::cross_volume::needs_copy(&from, into)? {
        return Ok(None);
    }
    Ok(Some(Event::CrossVolumeNeedsConsent {
        from,
        into: into.clone(),
    }))
}

/// Execute an admitted move, stopping at the first failure or copy-only
/// result. Every completed source removal remains recoverable in Trash.
pub(super) fn run(
    from: &[PathBuf],
    into: &Path,
    history: &mut History,
    send: &LocalEvents<'_>,
    cancelled: &AtomicBool,
) -> bool {
    run_with(
        from,
        into,
        history,
        send,
        cancelled,
        &mut crate::cross_volume::move_observed,
    )
}

type MoveEngine<'a> = dyn FnMut(&Path, &Path, &mut dyn FnMut(u64) -> bool) -> Result<crate::cross_volume::Moved, String>
    + 'a;

fn run_with(
    from: &[PathBuf],
    into: &Path,
    history: &mut History,
    send: &LocalEvents<'_>,
    cancelled: &AtomicBool,
    engine: &mut MoveEngine<'_>,
) -> bool {
    let was_available = history.available();
    let mut progress = ByteProgress::new();
    let mut batch = Batch::default();
    // What Undo could not keep: the move itself was done, so these are said
    // briefly rather than reported as a failure.
    let mut notes: Vec<ui::Presented> = Vec::new();
    let mut unreported_undo_failures = 0usize;
    let mut metadata_kept = true;
    let mut completed = 0usize;
    let mut outcome: Option<Outcome> = None;
    let total = from.len();
    let stopped = |reason: String, completed: usize| {
        failed_presented(ui::contextual(
            ui::counted(
                "move.copy.partial",
                total,
                &[("completed", &crate::regional::integer(completed))],
            ),
            reason.into(),
        ))
    };
    for source in from {
        if cancelled.load(Ordering::Relaxed) {
            outcome = Some(failed_presented(
                ui::counted(
                    "move.copy.cancelled",
                    total,
                    &[("completed", &crate::regional::integer(completed))],
                )
                .into(),
            ));
            break;
        }
        if !send(Event::Progress {
            percent: share_of(completed, total),
        }) {
            progress.listening = false;
            break;
        }
        // The engine's Undo record holds the original and its folder open
        // from its own admitted, no-follow traversal; room for them is made
        // before it starts.
        batch.reserve(history);
        let moved = engine(source, into, &mut |amount| {
            progress.record(amount, send, cancelled)
        });
        let moved = match moved {
            Ok(moved) => moved,
            Err(reason) => {
                outcome = Some(stopped(reason, completed));
                break;
            }
        };
        // A warning without a Trash item proves no completed move. It may
        // describe a kept original or an uncertain recovery location; keep
        // the engine's precise report and never invent success or Undo.
        metadata_kept &= moved.metadata_kept;
        let copy_only = moved.original_in_trash.is_none() && moved.warning.is_some();
        if !copy_only {
            completed += 1;
            if moved.destination != *source {
                match moved.undo {
                    Some(record) => batch.push(record),
                    None if notes.len() < 4 => {
                        let name = source.display().to_string();
                        notes.push(if moved.original_in_trash.is_some() {
                            ui::format_presented(
                                "move.copy.undo.unavailable.trash",
                                &[("name", &name)],
                                "undo.unavailable.detail",
                                name.clone(),
                            )
                        } else {
                            let destination = moved.destination.display().to_string();
                            ui::format_presented(
                                "move.copy.undo.unavailable.kept",
                                &[("name", &name), ("destination", &destination)],
                                "undo.unavailable.detail",
                                format!("{name}\n{destination}"),
                            )
                        });
                    }
                    None => unreported_undo_failures += 1,
                }
            }
        }
        if let Some(reason) = moved.warning {
            outcome = Some(stopped(reason, completed));
            break;
        }
        if !progress.listening {
            break;
        }
    }
    // Said once for the whole move, however many items it concerned.
    if !metadata_kept {
        notes.push(ui::key("metadata.not_kept").into());
    }
    if batch.dropped > 0 {
        notes.push(ui::counted("undo.batch.partial.copied", batch.len(), &[]).into());
    }
    if unreported_undo_failures > 0 {
        notes.push(
            ui::counted(
                "move.copy.undo.unavailable.more",
                unreported_undo_failures,
                &[],
            )
            .into(),
        );
    }
    batch.finish(history);
    let warnings = history.take_warnings();
    if !progress.listening {
        return false;
    }
    if history.available() != was_available && !send(Event::History(history.available())) {
        return false;
    }
    let outcome = outcome.unwrap_or_else(|| {
        Outcome::localized(
            ui::counted(
                "move.copy.completed",
                completed,
                &[("destination", &files::display_name(into))],
            ),
            false,
            None,
            None,
        )
    });
    send(Event::Done(finish_history_outcome(
        outcome, warnings, notes, true,
    )))
}

#[cfg(test)]
mod tests;

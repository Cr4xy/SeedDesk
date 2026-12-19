//! Worker-only inspection and admitted access changes for one exact selection.
use super::{next_foreground_identity, App, Request};
use crate::file_permissions::{Details, Selection};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionPhase {
    Inspecting,
    Ready,
    Applying,
    Failed,
}

/// A view keeps one held object only while it is open or an apply is pending.
/// Typed access bits and refusal detail survive a failed apply for correction.
#[derive(Clone, Debug)]
pub struct PermissionView {
    pub identity: u64,
    pub path: PathBuf,
    pub phase: PermissionPhase,
    pub draft_mode: Option<u32>,
    pub error: Option<String>,
    pub applied: bool,
    selection: Option<Selection>,
}
impl PermissionView {
    pub fn details(&self) -> Option<Details> {
        self.selection.as_ref().map(Selection::details)
    }
    pub fn editable(&self) -> bool {
        self.phase != PermissionPhase::Inspecting
            && self.phase != PermissionPhase::Applying
            && self.details().is_some_and(|details| details.editable)
    }
}

impl App {
    pub fn file_permissions(&self) -> Option<&PermissionView> {
        self.file_permissions.as_ref()
    }

    /// Capture a single current selection; no metadata or account lookup runs here.
    pub fn inspect_selected_permissions(&mut self) -> bool {
        if self.selection_count() != 1 || self.listing_selection_pending() {
            return false;
        }
        let paths = self.selected_paths();
        if paths.len() != 1 {
            return false;
        }
        self.inspect_file_permissions(paths[0].clone())
    }

    /// Inspect/refresh explicitly; later requests retire older read authority.
    pub fn inspect_file_permissions(&mut self, path: PathBuf) -> bool {
        if !self.worker_available
            || self.pending_work.is_some()
            || self
                .file_permissions
                .as_ref()
                .is_some_and(|view| view.phase == PermissionPhase::Applying)
            || self.remote.projected(&path)
        {
            return false;
        }
        let identity = next_foreground_identity();
        self.file_permissions = Some(PermissionView {
            identity,
            path: path.clone(),
            phase: PermissionPhase::Inspecting,
            draft_mode: None,
            error: None,
            applied: false,
            selection: None,
        });
        self.ask(Request::InspectFilePermissions {
            inspection: identity,
            path,
        });
        true
    }

    pub fn file_permissions_editable(&self) -> bool {
        self.worker_available
            && self.pending_work.is_none()
            && self
                .file_permissions
                .as_ref()
                .is_some_and(PermissionView::editable)
    }

    /// Closing an inspector releases its handle. An admitted apply keeps its
    /// recipient until the exact result arrives, including whole-window Close.
    pub fn close_file_permissions(&mut self) -> bool {
        if self
            .file_permissions
            .as_ref()
            .is_some_and(|view| view.phase == PermissionPhase::Applying)
        {
            return false;
        }
        self.file_permissions = None;
        true
    }

    /// Edit the view's draft without filesystem work or operation admission.
    /// Invalid typed bits stay visible with their error until corrected.
    pub fn set_file_permissions_draft(&mut self, mode: u32) -> bool {
        if !self.file_permissions_editable() {
            return false;
        }
        let view = self.file_permissions.as_mut().expect("editable view");
        view.draft_mode = Some(mode);
        view.applied = false;
        view.error =
            (mode & !0o777 != 0).then(|| "Choose only read, write and execute permissions.".into());
        true
    }

    pub fn apply_file_permissions(&mut self, mode: u32) -> bool {
        if !self.set_file_permissions_draft(mode) || mode & !0o777 != 0 {
            return false;
        }
        let view = self.file_permissions.as_mut().expect("editable view");
        let inspection = view.identity;
        let selection = view.selection.as_ref().expect("editable selection").clone();
        view.error = None;
        view.phase = PermissionPhase::Applying;
        self.ask(Request::ApplyFilePermissions {
            inspection,
            selection,
            mode,
        });
        true
    }

    fn finish_permission_result(
        &mut self,
        inspection: u64,
        path: Option<&std::path::Path>,
        result: Result<Selection, String>,
    ) -> bool {
        let applied = path.is_none();
        let expected_phase = if applied {
            PermissionPhase::Applying
        } else {
            PermissionPhase::Inspecting
        };
        let Some(view) = &mut self.file_permissions else {
            return false;
        };
        if view.identity != inspection
            || view.phase != expected_phase
            || path.is_some_and(|expected| view.path != expected)
        {
            return false;
        }
        match result {
            Ok(selection) if selection.path() == view.path => {
                view.draft_mode = Some(selection.details().mode & 0o777);
                view.selection = Some(selection);
                if applied {
                    view.error = None;
                    view.applied = true;
                }
                view.phase = PermissionPhase::Ready;
            }
            Ok(_) => {
                let actor = if applied {
                    "file helper"
                } else {
                    "file reader"
                };
                view.error = Some(format!(
                    "The {actor} answered for another item. Inspect it again."
                ));
                view.phase = PermissionPhase::Failed;
            }
            Err(reason) => {
                view.error = Some(reason);
                view.phase = PermissionPhase::Failed;
            }
        }
        true
    }

    pub(crate) fn permissions_inspected(
        &mut self,
        inspection: u64,
        path: PathBuf,
        result: Result<Selection, String>,
    ) -> bool {
        self.finish_permission_result(inspection, Some(&path), result)
    }

    pub(crate) fn permissions_applied(
        &mut self,
        inspection: u64,
        result: Result<Selection, String>,
    ) {
        self.finish_permission_result(inspection, None, result);
    }

    pub(crate) fn permissions_unconfirmed(&mut self) {
        if let Some(view) = &mut self.file_permissions {
            if matches!(
                view.phase,
                PermissionPhase::Inspecting | PermissionPhase::Applying
            ) {
                view.error = Some(
                    "The file helper stopped before confirming the result. Inspect the item again."
                        .into(),
                );
                view.phase = PermissionPhase::Failed;
            }
        }
    }
}

#[cfg(test)]
#[path = "permissions_flow_tests.rs"]
mod tests;

//! Read-only Paint business integration. Rendering and command presentation
//! belong to the GUI; these APIs never settle a draft or edit the picture.
use super::App;
use crate::{
    image::{FloodArea, Image},
    qr::{self, CopyTarget, Failure, RequestId, State},
};
use std::sync::Arc;

pub(super) struct Qr {
    review: qr::Review,
    epoch: Arc<()>,
    witness: Option<Witness>,
    copy: CopyState,
}

// Retaining the cheap immutable handles prevents allocation-address reuse
// from making a changed image/mask look like the captured source. It also
// forces an edit through Image's existing copy-on-write ownership contract.
struct Witness {
    image: Image,
    shape: Option<Arc<FloodArea>>,
    /// The piece that floated over it, and where.
    piece: Option<qr::Piece>,
    epoch: Arc<()>,
    source: qr::Source,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyState {
    Idle,
    Pending(CopyTarget),
    Copied(CopyTarget),
    Failed(CopyTarget),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestError {
    PendingEdits,
    Snapshot(Failure),
}

fn decode(gray: &qr::GrayImage, cancel: &qr::Cancellation) -> Result<Vec<qr::Code>, Failure> {
    paint::qr_provider::decode(gray.width(), gray.height(), gray.pixels(), || {
        cancel.is_cancelled()
    })
    .map_err(|error| match error {
        paint::qr_provider::Error::Cancelled => Failure::Cancelled,
        paint::qr_provider::Error::NoMemory => Failure::NoMemory,
        paint::qr_provider::Error::Dimensions => Failure::InvalidSnapshot,
        other => Failure::Provider(other.to_string()),
    })
}

impl Default for Qr {
    fn default() -> Self {
        Self {
            review: qr::Review::new(decode),
            epoch: Arc::new(()),
            witness: None,
            copy: CopyState::Idle,
        }
    }
}

impl App {
    /// False while the visible picture/selection is still being decided.
    /// A piece that floats where it was let go is read lying there; a Decode
    /// request never lands it, finishes lettering, releases a drag, accepts a pending transform or changes document state.
    pub fn qr_can_decode(&self) -> bool {
        !self.opening()
            && !self.image_work.busy()
            && !self.region_work.busy()
            && self.whole_transform.is_none()
            && self.floating_scale.is_none()
            && self.region_cancel.is_none()
            && self.shape_wait.is_none()
            && self.drag.is_none()
            && self.pen.active.is_none()
            && self.polygon.is_none()
            && self.lettering.is_none()
            && !self.standing()
    }

    fn qr_source(&self) -> qr::Source {
        qr::Source {
            context: self.document_context,
            revision: self.document.revision(),
            selection: Arc::as_ptr(&self.qr.epoch) as usize as u64,
            area: self.selection,
        }
    }

    fn qr_piece(&self) -> Option<qr::Piece> {
        self.floating.as_ref().map(|floating| qr::Piece {
            image: floating.image.clone(),
            x: floating.x,
            y: floating.y,
        })
    }

    fn qr_source_live(&self) -> bool {
        self.qr_can_decode()
            && self.qr.witness.as_ref().is_some_and(|witness| {
                witness.source == self.qr_source()
                    && Arc::ptr_eq(&witness.epoch, &self.qr.epoch)
                    && std::ptr::eq(witness.image.argb().as_ptr(), self.image.argb().as_ptr())
                    && witness.image.width() == self.image.width()
                    && witness.image.height() == self.image.height()
                    && match (&witness.shape, self.chosen_shape()) {
                        (None, None) => true,
                        (Some(old), Some(current)) => std::ptr::eq(Arc::as_ptr(old), current),
                        _ => false,
                    }
                    && match (&witness.piece, &self.floating) {
                        (None, None) => true,
                        (Some(old), Some(now)) => {
                            (old.x, old.y) == (now.x, now.y)
                                && old.image.storage_identity() == now.image.storage_identity()
                        }
                        _ => false,
                    }
            })
    }

    /// Only the deliberate Decode action calls this. One active request and
    /// one newest pending request share immutable pixels with the editor.
    pub fn qr_request(&mut self) -> Result<RequestId, RequestError> {
        if !self.qr_can_decode() {
            return Err(RequestError::PendingEdits);
        }
        let source = self.qr_source();
        let area = source.area.unwrap_or_else(|| self.image.bounds());
        paint::qr_provider::validate_dimensions(area.width as usize, area.height as usize)
            .map_err(|_| RequestError::Snapshot(Failure::InvalidSnapshot))?;
        let shape = self.chosen_shape().and(self.shape.clone());
        let piece = self.qr_piece();
        let snapshot = qr::Snapshot::new(source, self.image.clone(), shape.clone())
            .map_err(RequestError::Snapshot)?
            .under(piece.clone());
        self.qr.witness = Some(Witness {
            image: self.image.clone(),
            shape,
            piece,
            epoch: self.qr.epoch.clone(),
            source,
        });
        self.qr.copy = CopyState::Idle;
        let request = self.qr.review.request(snapshot);
        self.repaint.whole();
        Ok(request)
    }

    pub fn qr_state(&self) -> &State {
        self.qr.review.state()
    }

    pub fn qr_copy_state(&self) -> &CopyState {
        &self.qr.copy
    }

    /// Cancel is immediate on the window thread. The finite worker retains
    /// its admission until its child is reaped and both pipe threads finish.
    pub fn qr_cancel(&mut self) {
        self.qr.review.cancel();
        self.qr.witness = None;
        self.qr.copy = CopyState::Idle;
        self.repaint.whole();
    }

    pub(super) fn qr_source_changed(&mut self) {
        if self.qr.witness.is_none() && matches!(self.qr.review.state(), State::Idle) {
            return;
        }
        self.qr.review.clear();
        self.qr.witness = None;
        self.qr.epoch = Arc::new(());
        self.qr.copy = CopyState::Idle;
    }

    pub(super) fn qr_busy(&self) -> bool {
        self.qr.review.needs_poll()
    }

    pub(super) fn poll_qr(&mut self) {
        if self.qr.witness.is_some() && !self.qr_source_live() {
            self.qr_source_changed();
            self.repaint.whole();
        }
        let before = self.qr.review.needs_poll();
        let source = self.qr_source();
        self.qr.review.poll(source);
        self.repaint.whole_if(before);
    }

    /// A press must retain Results::copy_target(index). This revalidates the
    /// live source independently of the polling clock, before any effect.
    pub fn qr_copy(&mut self, target: CopyTarget) -> bool {
        if self.qr_text_for_copy(&target).is_none() {
            return false;
        }
        self.qr.copy = CopyState::Pending(target.clone());
        self.effects.push(super::Effect::OfferQrCopy(target));
        self.repaint.whole();
        true
    }

    /// Called again immediately before publication, never from a row index
    /// reconstructed after a new result. Returns the complete inert text.
    pub fn qr_text_for_copy(&self, target: &CopyTarget) -> Option<&str> {
        if !self.qr_source_live() {
            return None;
        }
        self.qr.review.text_for_copy(target, self.qr_source())
    }

    /// Truthful native clipboard publication receipt. An accepted publication
    /// is not inferred merely from queuing a Copy effect.
    pub fn qr_clipboard_offered(&mut self, target: CopyTarget, accepted: bool) {
        if self.qr.copy != CopyState::Pending(target.clone()) {
            return;
        }
        self.qr.copy = if accepted {
            CopyState::Copied(target)
        } else {
            CopyState::Failed(target)
        };
        self.repaint.whole();
    }
}

#[cfg(test)]
#[path = "qr_review_tests.rs"]
mod tests;

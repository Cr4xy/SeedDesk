//! Native-client proxy form's business API, independent of the NetworkManager
//! connection editor. Register this leaf from the Network module.
//!
//! Use `ProxyWorker::with_workers` with the application's common `RunWorkers`,
//! set its wake, and submit `ProxyRequest::Load`. Retain a run-owner clone
//! outside the window state and finish it after the shell returns.
//! Construction does no I/O; load/save do not need NetworkManager or a bus.
//! After wakes, call poll: its typed token/event is already applied or refused.
//! Render model(); send edits through set_mode/edit, submit Save or Reload,
//! and use cancel for draft cancellation. Edits/cancel refuse while pending;
//! discard_read invalidates an obsolete read, but never cancels a started save.
//! A pending Save blocks page/window close: keep it visible until poll returns
//! its terminal receipt. Invalidate read results when leaving the page, and call
//! finish only after the window loop exits to join retained finite work. With
//! a common run owner, drop this page normally and finish that retained owner.
//! The following lower-level model API is also available. Render
//! `ProxyMode::ALL` and `ProxyField::ALL`; the draft exposes `mode`,
//! `http_proxy`, `https_proxy`, `bypass`, plus value/set and fields_enabled.
//! Validate before submitting: `Validation` identifies the failing field and
//! a content-free error enum that the UI may localize. `can_save` includes
//! readable baseline, dirty input and validation. Submit `save` on an owned
//! worker, then return the whole controller; failures retain raw input. Cancel
//! calls `cancel` (no I/O). Explicit Reload calls `reload` on a worker and
//! discards edits only after success. Mode changes do not clear inactive text.
//!
//! Display that blank scheme endpoints mean direct, loopback always bypasses
//! Manual mode, and changes apply to newly constructed shared native HTTP
//! clients. This preference does not cover arbitrary applications or services.
//! No SOCKS, PAC/WPAD, credentials, proxy passwords or JavaScript resolver.

#[allow(unused_imports)] // Public form API; the renderer may use only a subset.
pub use seeddesk_app_services::proxy::{
    Preference, ProxyActivation, ProxyDraft, ProxyError, ProxyField, ProxyMode, ProxyPreferences,
    SaveOutcome, Store, Validation, ACTIVATION, ACTIVATION_NOTICE, EMPTY_ENDPOINT_NOTICE,
    ENDPOINT_NOTICE, LOOPBACK_NOTICE,
};

#[allow(unused_imports)]
pub use seeddesk_app_services::proxy::worker::{
    ProxyEvent, ProxyOutcome, ProxyRequest, ProxyToken, ProxyWorker, ProxyWorkerError,
};

# Paint QR reading

Choose **Read QR codes** to review codes in the stable whole picture or current selection, then deliberately **Copy** a result (`apps/paint/src/qr_panel.rs` supplies the shared dialog). Pending edits must be settled first; reading never changes pixels or finishes an edit.

| Call | Contract |
| --- | --- |
| `qr_can_decode() -> bool` | True only for stable whole picture or selected rectangle/mask; false for floating pieces, drags, lettering/polygon drafts, pending open/transform/region work, and document questions. Never settles any edit. |
| `qr_request() -> Result<qr::RequestId, app::qr_review::RequestError>` | Call only on deliberate Decode. `PendingEdits` refuses without changing pixels/drafts; `Snapshot(Failure::InvalidSnapshot)` reports invalid dimensions or selection/mask bounds. New explicit requests cancel the obsolete active job and replace the one latest pending snapshot. |
| `qr_state() -> &qr::State` | Read-only current review; `App::tick` already polls. Construction and polling do no unsolicited decoding. |
| `qr_cancel()` | Immediate cancel/dismiss and Copy revocation; kills/reaps and drains finite worker off the UI thread. |
| `qr_copy(target: qr::CopyTarget) -> bool` | Deliberate Copy only; queues effect only if this exact result and live source still match. Capture `Results::copy_target(index)` at press start and retain through release (never reconstruct from a changed row). |
| `qr_copy_state() -> &app::qr_review::CopyState` | `Idle`, `Pending(target)`, `Copied(target)`, `Failed(target)`. Only the native publication bool produces `Copied`. |

- `State`: `Idle`, `Loading { request, source }`, `Pending { request, source }` (cancelled older worker still draining before newest explicit request can start), `NoneFound { request, source }`, `Single(Results)`, `Multiple(Results)`, `Failed { source, reason }`, `Cancelled`.
- `Results::codes()` returns all detected rows: `Code::Text(String)` (strict UTF-8, no length cutoff or normalization; empty string is readable, not `NoneFound`) or `Code::Unreadable` (invalid UTF-8 or per-code decode error; no Copy target). `NoneFound` is distinct from unreadable. `Failure` distinguishes invalid snapshot, allocation, cancellation, stopped worker, and provider failure; provider detail is inert external diagnostic text, and GUI presentation needs localized headings.
- Decoded content is inert data: no link recognition/activation, URL opening, automatic clipboard copy, periodic worker, history, cloud, camera, or idle loading. Review must retain/show complete text with scrolling as needed; do not pass it through a bounded editable field that truncates or autocorrects. Representative exact payloads: `SeedDesk QR\n\0ok`, `https://example.invalid/\n\0雪`, and an empty string.
- Completion and Copy check pixel buffer ownership, document context/revision, selection generation/rectangle, and exact mask ownership. Retained immutable handles prevent pointer reuse and force copy-on-write edits. Selection/mask/floating mutations revoke selection generation; same-box reselection also revokes an old target. Any unsettled floating or draft state refuses publication. Decode never changes pixels, lands a piece, or releases a pending transform just to obtain a picture.
- Shell resolves `qr_text_for_copy(&target)` immediately before publication, allocates the whole text with `try_reserve_exact`, calls the shared explicit `copy_text` clipboard API (so deliberate empty text is published as an empty payload rather than treated as no selection), and records `qr_clipboard_offered(target, accepted)`.
- Native build requirements, licensing, and provider limits are in [QR_PROVIDER_REVIEW.md](APP_PAINT_QR_PROVIDER_REVIEW.md).

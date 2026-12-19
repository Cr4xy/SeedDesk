# Email composition handoff

`org.freedesktop.portal.Email` version 4 at `/org/freedesktop/portal/desktop` hands a draft to the person's email program; SeedDesk neither sends mail nor implements accounts/SMTP. Attachment-free drafts become one ordinary `mailto:` link opened exactly as OpenURI opens links (as `xdg-desktop-portal-gtk` hands drafts to the default `mailto:` handler). Only drafts with attachments, or drafts too long for a link, need an explicitly qualified installed client. An app held to no network or to its own domains starts neither: its `mailto:` link and its `Begin` are refused (`desktop/outward.rs`, `confined_network`).

## Public contract

- [`ComposeEmail(s parent_window,a{sv} options) -> o handle`](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Email.html) uses the shared owner-bound Request lifecycle.
- Optional fields: string `address` (additional to `addresses`), ordered string arrays `addresses`/`cc`/`bcc`, string `subject`/`body`, received-descriptor indexes `attachment_fds`, and opaque string `activation_token`.
- Exact types and unique keys are required. Addresses follow the frontend's HTML email grammar; `subject` has <= 200 Unicode characters and no CR/LF/NUL; `body` stays opaque apart from refusing NUL. Wrong types, invalid/unreferenced descriptors, and legacy attachment paths fail the entire request; no requested file is silently omitted.

## Drafts without attachments

- Encodes `address`, `addresses`, `cc`, `bcc`, `subject`, and `body` with the same `mailto:` encoder as the declared path. When the link fits OpenURI's 2048-byte limit (`resource_choice::MAX_URI`), the worker hands it to [`open_uri::open_link`](../../../crates/seeddesk-portal-service/src/portal_dbus/open_uri.rs) with the original caller's pinned process identity; the generation sees an ordinary OpenURI link request.
- No declaration is needed: every program claiming `x-scheme-handler/mailto` (Flatpaks included) is a candidate. The person's `mailto:` default opens without a question; without one, the Explorer chooser asks and may save Always as the default; with no such program it shows its empty list. A refusal reaching an open chooser is shown there.
- Begins no generation composition operation and stages no files. Response is `0` once handoff is confirmed, `1` when the person cancels the chooser, and `2` with `handoff_failed` on refusal or `handoff_unconfirmed` when the handoff may have happened unconfirmed. Longer drafts take the declared path below.

## Qualified clients and transport

- Drafts with attachments, and attachment-free drafts too long for a link, go only to an installed non-Flatpak desktop entry claiming `x-scheme-handler/mailto`, supporting direct URI transport, and declaring exactly one profile:
  - `X-SeedDesk-Email=mailto-v1`: Preserve all recipients, cc/bcc, subject, and body; no attachments.
  - `X-SeedDesk-Email=mailto-attachments-v1`: Also accept every repeated `attachment` value as a file URI.
- Absent/duplicate/unknown declarations are ineligible without affecting ordinary URI associations; SeedDesk never adds declarations automatically. The existing association suggests an eligible default; otherwise the chooser asks, and no eligible handler means failure. Since callers like flatpak-xdg-utils' `xdg-email` display nothing for Response 2, the generation then also shows a SeedDesk notification, "Email draft not opened", naming the attachments, the draft's length, or the missing program as the reason, carrying no draft content.
- Native transport replaces one whole URI argument in literal argv; D-Bus uses `org.freedesktop.Application.Open(as,a{sv})` on a fresh private bus with exact recipient checks. Both revalidate source, full recipe, and protected executable; shell/interpreter, terminal, working-directory, and unproven sandbox recipes are unsupported.
- Recipient order/duplicates and raw attachment filename bytes survive URI encoding. Limits: 32 KiB serialized launch payload, <= 64 native argv entries (including the executable), 16 attachments, and 32 options; excess is refused, never truncated.

## Caller, attachments and custody

- Broker-authenticated helper, launch, and delegated caller facts establish identity; claimed IDs, PIDs, and Flatpak metadata do not. Live parent handles must belong to that launch's current canonical window; stale handles open without a parent.
- Attachments require readable regular descriptors, including deleted files; positional copying preserves caller offset. Staging compares `fstat` length and `mtime`/`ctime` before and after copying and checks EOF at the end, failing the batch on invalid length, detected source change, write-only descriptors, directories, or sockets (on unsealed Linux regular files, concurrent same-length in-place overwrites within one coarse timestamp tick or through `MAP_SHARED` cannot be atomically detected). Repeated FDs or names each receive a distinct staged path.
- Native `O_PATH` reopening is unsupported because process identity cannot prove the sending thread's read restrictions (including attachment requests from [Qt 6.10.0's O_PATH adapter](https://github.com/qt/qtbase/blob/v6.10.0/src/gui/platform/unix/qdesktopunixservices.cpp), without affecting attachment-free opening). Reopening a sandbox `O_PATH` source needs both an independently authenticated principal and exact source-document read grant; neither grants the target access.
- Whole-file disk reservation precedes read-only staging in the private session temporary tree. An exact-object manifest and receipt bind the batch to its caller, selection, and transport; recipient-view checks precede handoff (proving neither composer reads nor readiness). Unsupported storage/reservation failure fails all.
- Definite prepublication refusal/cancellation removes only owned provisional files. Acknowledged **or ambiguous** publication retains one physical copy per attachment until session cleanup; `Request.Close`, helper exit, token expiry, and timeouts cannot prove the composer finished using files. No fixed attachment-content cap or extra custody daemon. Details: [attachment custody](../../../crates/seeddesk-portal-service/src/portal_dbus/email_compose/custody.rs).

## Commitment and reload

- One operation adopts at most one launch; lost replies, reload, and duplicate publication never trigger another dispatch or automatic default save. Native exec acceptance or the exact D-Bus recipient's empty `Open` reply acknowledges handoff, not composer readiness, attachment reads, or mail delivery. Unknown publication is unconfirmed and retains files. Saving a default additionally requires confirmed handoff, current selection, live owner/parent, and its committed write claim.
- Close/owner/bus loss cancels future work and suppresses late replies; after publication it cannot retract delivery or revoke files. Cancelled workers stay charged until actual finish or kernel-proven helper death, never a timeout. Accepted/rejected checkpoints preserve operation authority and running windows. The generation remembers a request only while its operation lives; the helper admits each request handle once per sender, so a finished request does not return. See [generation operations](../../../crates/seeddesk-desktop/src/desktop/email_compose/operations.rs).
- Language changes update owned wording without altering user content, selection, credentials, or expiry.

## Bounds and validation

- Bounds: 8 Requests and 16 unfinished workers per helper; 32 generation operations (including cancelled unfinished work); chooser presentation bounded to 8; capacity-1 source/image and liveness readers; active work uses bounded probes/copies, with no idle custody service.
- Deterministic fixtures cover fields, exact bytes/objects, cancellation, storage, commitment, reload, and custody. Controlled private-bus peers observe structured `Open` and attachment access beyond helper lifetime. Injected admission facts do not prove kernel authentication; separate identity/recipient fixtures cover that.
- [Evolution 3.62.1 source](https://gitlab.gnome.org/GNOME/evolution/-/blob/3.62.1/src/composer/e-msg-composer.c) is compatible with query fields/repeated attachment URIs using literal argv; this is neither an installed-client result nor a qualification declaration.

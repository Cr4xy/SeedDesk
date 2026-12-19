# DynamicLauncher

SeedDesk implements the native `APPLICATION` slice of
[org.freedesktop.portal.DynamicLauncher v1](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.DynamicLauncher.html):
approved apps can create named menu entries/icons, read, launch, and remove them.

## Supported slice and upstream compatibility

`SupportedLauncherTypes=1` supports current registered native payloads and protected installed native direct-Exec apps with authenticated original launch, image, and source (fixed default recipe only). Unsupported: unidentified callers, mutable loaders/interpreters, `Terminal`/`DBusActivatable`/`Path`/Flatpak recipes, resource field codes, MIME associations, required parameters, and web targets. Parser support alone grants no execution permission.

| Method | Input | Result |
| --- | --- | --- |
| PrepareInstall | `ssva{sv}` parent, name, serialized icon, options | `o` Request; Response with selected name/icon and token |
| Install | `sssa{sv}` token, desktop ID, entry, options | empty |
| Uninstall | `sa{sv}` ID, options | empty |
| GetDesktopEntry | `s` ID | `s` contents |
| GetIcon | `s` ID | `vsu` icon, format, size |
| Launch | `sa{sv}` ID, options | empty (`activation_token` forwarded) |
| RequestInstallToken | `sva{sv}` name, icon, options | `NotAllowed` |

SeedDesk has no silent-token allowlist; consent never enables that route. Tokens are single-use and expire within 5 minutes. IDs require the exact owner namespace, `.`, and a nonempty suffix ending `.desktop`. Read/launch/remove address only proven portal-owned entries.

## Authority, consent, and reload

- **Authority**: generation policy joins broker-authenticated helper/caller, original launch domain, image revision, and full recipe to the current registered/installed source. App IDs, build IDs, recipe hashes, and Flatpak metadata cannot establish installation authority or sandbox identity.
- **Consent dialog**: separates verified requester from editable opaque name and immutable icon; only local physical input approves; icon editing is unavailable; name editing follows the request flag; scrolling keeps answers reachable; language changes preserve drafts and untrusted content.
- **Tokens & reload**: tokens bind owner/namespace, installation, recipe, executable, and live route; consumed before final parsing/IO; cancellation revokes even an unconsumed completed approval; owner closure cancels pending work. Accepted reload quarantines retained authority until fresh validation, preserving original deadlines/budgets; rejected reload preserves the predecessor; unfinished gestures/queued launches are not restored. Details: [authority](../../../crates/seeddesk-desktop-applications/src/dynamic_launcher/authority/mod.rs) and [admission](../../../crates/seeddesk-desktop-applications/src/dynamic_launcher/admission/mod.rs).

## Parsing and publication

- **Desktop entries**: new entries need one `Application` group and valid unique keys/escapes; `Exec` is typed (no shell) and must match the selected native default argv and pinned executable; unrelated `TryExec` is refused. Approved `Name`/`Icon` replace incoming localizations; external entries keep their ordinary parser.
- **Icons**: serialized `GBytesIcon` PNGs, <=4 MiB encoded, square 1–512 px, <=1 MiB decoded RGBA; full validation runs off-thread; JPEG, SVG, APNG, and interlacing are unsupported.
- **Store**: the [owned store](../../../crates/seeddesk-desktop-applications/src/dynamic_launcher/store/mod.rs) publishes immutable paired entry/icon/provenance revisions with exclusive creation and exact-revision replacement/removal. User/foreign files are preserved (even replacement symlinks with identical targets); store/export must share a filesystem; there is no arbitrary writer, recursive removal, or app-data deletion.
- **Receipts & recovery**: receipts distinguish preparation, publication, removal, uncertain synchronization, and retained foreign/cleanup objects. Failure after publication may have mutated storage; late owner loss preserves receipts and catalog invalidation; recovery that republishes rechecks current source/recipe/image/namespace; unknown crash debris is retained; staged-icon cleanup requires exact receipts and no remaining readers or authority references.

## Catalog and activation

- **Catalog**: exports use the normal XDG catalog with full raw occupancy/precedence checks (including hidden/malformed entries and aliases); mutation fences stale scans; removal reveals lower-precedence entries. Visible menu icons load lazily via the bounded store worker, without arbitrary path reads or decoding in painting.
- **Durable `Exec`**: uses the installed account runtime's export mode and bounded owned selector (addressing only, never authority); changing installed export mode requires landing and **Restart SeedDesk**.
- **Activation**: menu/shortcut activation retains original physical input before worker IO; public `Launch` preserves its supplied activation bearer; revalidation checks the exact bundle and current source/image/recipe within the original 3-second deadline; a saved path cannot authorize launch. See [generation activation](../../../crates/seeddesk-desktop/src/desktop/dynamic_launcher_activation.rs).

## Bounds, costs, and evidence

- **Concurrency & quotas**: each helper admits 8 public ops; generation preparation/activation admits 4 and shares 1 bounded reader. Tokens/prompts, transfers, and icon caches have separate quotas. Storage caps at 4096 slots, 16 revisions/slot, and 256 MiB / 8192 private objects (retained debris counts). See [store limits](../../../crates/seeddesk-desktop-applications/src/dynamic_launcher/store/mod.rs).
- **Costs**: PNG decoding, executable preparation, and bundle verification run on demand; writes include entries, icons, receipts, and directory sync; queue/storage latency can refuse the original deadline; no idle sweep or periodic writer runs.
- **Evidence**: module unit tests (`dynamic_launcher/*/tests.rs`, `desktop/dynamic_launcher_*_tests.rs`) cover consent, parsing, ownership, transactions, failure receipts, recipes, and reload; `src/compositor/headless/dynamic_launchers.rs` covers public v1 discovery, refusal of silent tokens and unbound callers, and standing clients across a real generation replacement.

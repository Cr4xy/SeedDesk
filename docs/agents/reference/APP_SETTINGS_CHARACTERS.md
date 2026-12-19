# Character reference model and interface boundary

`App.characters` is a non-GUI `Model` (default `Closed`: constructing Settings or Keyboard neither decodes nor scans the data). `App::poll` collects worker completions; the shared worker wakes the existing Settings loop with no timer, file reads, network, background service, or persistent writes added.

## Interface boundary and actions

The interface owns layout, controls, its search field, and stable press targets, forwarding deliberate actions while provider and clipboard handling stay here:

- Open Find a character: `App::open_characters()`
- Change query: `App::query_characters(String)`
- Review one current row: `App::select_character(Scalar)`
- Copy reviewed scalar: `App::copy_character(&mut input.clipboard, pressed_scalar)`
- Close reference: `App::close_characters()`
- Retry failure: `app.characters.retry()`
- Next page / return to first: `app.characters.next_page()` / `first_page()`

## Lifecycle, state, and records

- Call close when dismissed or when its containing tool is removed; model destruction also closes it. Closing invalidates pending identities, cancels the active scan, discards the latest queued query, clears the session's data cache, and drops results.
- A worker's local source borrow ends on its next cancellation check; an in-progress decode is finite and off the window thread. Replies contain only result rows and cannot retain the source cache. Reopening queues behind a still-finishing worker and never accepts its answer.
- `state()` distinguishes `Closed`, `Loading`, `Searching`, `Empty`, `NoMatch`, `Ready`, `Error(reason)`, and worker `Unavailable`.
- `rows()` exposes at most 64 review records in scalar order; `has_next()` means there is another page (not that remaining matches were dropped), with no invented total count. Query or page changes clear selection immediately; older rows can remain visible while busy, but `select` and Copy refuse them. Only the newest request queues, and obsolete replies never update state.
- Each `Character` holds its canonical `Scalar`, optional formal English `name`, and all formal `aliases` with `AliasKind`; an alias-only control has no invented formal name. `Scalar::value()` gives the character for painting, and `codepoint()` gives its fixed `U+00B1` spelling. `review()` returns only the selected current record; `selected()` is a scalar identity (never a row index), preserved by the interface from press to release using shared controls and stable-list rules for asynchronous rows.

## Matching, clipboard, and verification

- Query folding uses the shared search query once, comparing ASCII Unicode name spans case-insensitively and accepting hyphens as breaks or joined spelling; every query word must occur in one formal name or alias. Exact `U+` lookup accepts valid unnamed scalars and rejects surrogates and values above `U+10FFFF`. Range matching compares a borrowed prefix and stack-held hexadecimal digits; only returned review records format their pattern names. There is no eagerly expanded scalar/name table or offset index.
- Examples (the complete pinned provider can return other matches): `plus minus` includes `PLUS-MINUS SIGN`, `U+00B1`, glyph `±`; `nul` finds aliases for `U+0000` without a formal name; `U+1F600` reviews `GRINNING FACE`; `cjk ideograph` has successive pages of algorithmic names.
- Searching, selecting, reviewing, and creating a `CopyIntent` never publish. The adapter's explicit Copy validates the pressed scalar against the current review, calls existing native `Clipboard::copy(String)` once, and publishes only that scalar's UTF-8 (for `±`, bytes `C2 B1`). The clipboard owns its immutable snapshot independently of subsequent queries, selection, or close. `copy_state()` records `Idle`, `Copied(scalar)`, or `Refused(reason)` (distinguishing closed, pending, missing/changed selection, and unavailable native publication); a failed Copy leaves preceding clipboard contents intact.
- UI must report missing glyphs honestly: a Unicode name is not font coverage. Provider bytes/provenance are in the third-party README. Completion fixtures are deterministic; runtime RSS/query latency and glyph-cache cost need measurement.

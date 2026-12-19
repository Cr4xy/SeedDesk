# Application notification choices

Settings → Personal → Notifications offers **Alert** (default), **History only**, and **Off** for each authenticated application source. Do Not Disturb (DND) suppresses application popups and sounds independently; critical urgency bypasses neither.

| Choice | Effect |
| --- | --- |
| Alert | Popup, sound, history, actions, and unread count. |
| History only | History, actions, and unread count, without popup or sound; removes matching live popups. |
| Off | Discards new arrivals, closes their active service IDs (reason 4), deactivates known records, and marks prior history read; preserves that history. |

Returning to Alert never replays old notifications. Replacements use the current choice; reconnection restatements never replay popups or sounds. Enabling DND clears current popups. Trusted shell and device producers retain their own routing and DND rules. Source metadata grants no action authority.

## Source identity

- Preferences use broker-authenticated launch identity: `catalog:<id>` for catalog applications and `desktop:<exact desktop_id>` for supported installed-entry launches, including autostart, file opening, and SeedTerm. The latter requires the installed entry in broker-supplied launch context. Namespaces are distinct; a surviving authenticated launch can retain its catalog key when metadata vanishes.
- Bare generic launchers, bare SeedTerm, unknown applications, untracked processes, and old history without provenance remain unclassified. Notification labels, `app_name`, `desktop-entry` hints, bus names, and executable names cannot choose a preference key.
- Host binds each service incarnation to its authenticated process and source. Failed or unavailable source lookup holds bounded input rather than admitting it as unclassified; only an explicit successful null result does that. Disconnect or capacity refusal discards pending content; recovery collects held arrivals without replaying alerts. Close retries stay with that binding; actions never replay across disconnects. See [`notification_policy.rs`](../../../crates/seeddesk-desktop/src/desktop/notification_policy.rs) for identity and admission details.

## State and persistence

- Edits apply immediately to the session. Settings and the notification center use the same tagged save path; only a receipt matching the latest desired choices clears **unsaved**. A failed save keeps an actionable error and **Retry saving**; retry saves the latest choices. An unreadable profile is recovered before any write, preserving session edits. Arrivals and queries never write preferences. Pending saves and their semantic errors survive reload; stale receipts cannot replace newer choices.
- `PersistentState.notification_preferences` defaults missing entries to Alert and omits explicit Alert entries. Keys have a `catalog:` or `desktop:` namespace, a nonempty control-free ID, and a 256-byte limit. Invalid keys/modes and profiles above 64 KiB are refused; unknown top-level profile fields survive.
- Additive `GenerationState.notification_policy` retains provenance only for the shared 32-record notification archive and at most 128 live launch observations, removed on exit. There is no permanent seen-source history.

## Settings page and service

- **Page:** Rows combine catalog apps, authenticated observations, and saved overrides. Missing metadata never disables a saved choice. Labels and icons come from application metadata, never notification content. Unavailable replies leave the previous view visibly stale and disable edits. Uncertain mutations are queried once, never automatically resent. The open page refreshes every 2 s; painting uses cached state. Stable row tokens prevent delayed actions from selecting a replacement row.
- **Service:** Only broker-authenticated Settings may call descriptor-free `notification_preferences` version 1. Strict requests carry `offset` and one operation: `query`, `set` (`source`, `mode`: `alert`, `history`, `off`), `set_dnd` (boolean `enabled`), or `retry`.
- **Responses & access:** Return `version`, `rows` (`source`, `label`, nullable `icon`, `mode`, `available`), `offset`, `next`, `do_not_disturb`, `saving`, `unsaved`, `error`, and `unclassified`. Pages have at most 12 rows (shorter to fit 64 KiB; use the returned continuation). Saved unavailable sources remain editable. Queries expose no notification text; locked queries expose no source rows or unclassified count. Lock, authentication, and modal capture/questions refuse edits. The [Settings service](../../../apps/settings/src/pages/notifications/service.rs) and [policy implementation](../../../crates/seeddesk-desktop/src/desktop/notification_policy.rs) define field bounds and thumbnail encoding.
- **Coverage & legacy service:** Deterministic generation, Settings, and HeadlessSession tests cover identity, policy, save recovery, and presentation. Legacy `GetCapabilities` remains `actions`, `body`, `icon-static`; shell cue playback adds no notification sound server capability. The legacy service reads a file-path picture only in the sender's own view: inside a SeedDesk-sandboxed launch's sandbox; never for a Flatpak or another sandboxed sender (which use icon names, image data, or the portal); on the host for unsandboxed senders whose view it can check (excluding a non-dumpable process). Picture files above 1 MiB are refused.

## Notification portal version 1

The private desktop portal serves Notification version 1 through the same archive, preferences, and DND policy. See [Notification portal](NOTIFICATION_PORTAL.md) for its public methods, authenticated scope, retained actions, and limitations.

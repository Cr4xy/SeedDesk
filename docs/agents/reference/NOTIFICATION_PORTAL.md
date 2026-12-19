# Notification portal

SeedDesk serves Notification version 1 on each application's private desktop
portal, via the single [notification archive and policy](NOTIFICATIONS.md); there
is no second notification center.

## Public contract

- `org.freedesktop.portal.Notification` at `/org/freedesktop/portal/desktop`
  provides `AddNotification(s,a{sv})` and `RemoveNotification(s)`, both returning
  unit (including fire-and-forget calls), with no Request object, handle token,
  or Response. Only property: `version` (`u = 1`); `SupportedOptions` is unknown.
- Opaque string IDs belong to the authenticated application source: later
  authorized launches can replace or remove their exact ID; another source
  cannot. A successful reply confirms policy processing, not banner display.
  Notifications can outlast their sender, per the released
  [version-1 interface](https://github.com/flatpak/xdg-desktop-portal/blob/1.18.4/data/org.freedesktop.portal.Notification.xml).

## Identity and lifetime

- Admission requires the broker's exact caller birth, authenticated helper,
  original launch domain, retained native executable image, and actual launch
  recipe; installed sources also need the current selected installation/recipe
  and protected pinned bytes.
- Changed arguments, environment, entry, or binary cannot relabel an old launch
  or receive a historical target. Unsupported/unresolved recipes, unknown
  installed callers, and unattested sandboxes fail closed. Labels, notification
  hints, bus names, permission keys, and Flatpak metadata grant no identity or
  activation rights.
- Add/Remove recheck current source and executable evidence before committing;
  closure, expiry, or late worker completion cannot commit pending content.
  Archive and action metadata change together; target-budget refusal leaves both
  unchanged. **Off** admits no new history or targets and deactivates the older
  owned revision. Portal revisions never become numeric legacy notification
  close/invoke calls.
- Sender/helper/bus loss cancels unfinished calls and live callbacks while
  preserving committed history and its checked application activation binding.
  Withdrawal or archive eviction retires actions; changed/missing installation
  disables dispatch while history remains. Compatible reload revalidates
  unchanged source/image facts and live routes (restoration alone grants no
  action authority); a rejected generation leaves the active generation's
  approvals intact.
- Implementation:
  [parsing and wire contract](../../../crates/seeddesk-portal-contract/src/notification_portal.rs),
  [public transport](../../../crates/seeddesk-portal-service/src/portal_dbus/notification.rs),
  [admission](../../../crates/seeddesk-shell-notifications/src/notification_portal/admission.rs),
  [lifetime](../../../crates/seeddesk-shell-notifications/src/notification_portal/lifetime.rs),
  and the generation's `portal_notification_*.rs` files beside
  [its service](../../../crates/seeddesk-desktop/src/desktop/portal_notification_service.rs)
  and [click handling](../../../crates/seeddesk-desktop/src/desktop/portal_notification_clicks.rs).

## Actions and activation

- Posting never launches an application. Activation requires a current libinput
  local gesture; source preparation retains that original one-use right with a
  five-second expiry. Worker completion, restored history, and
  Wayland/portal-injected or worker-synthesized input cannot create or renew it
  (kernel virtual input devices such as `/dev/uinput` and `/dev/uhid` are
  delivered by libinput as hardware input). Dispatch rechecks source, recipe,
  revision, privacy, and exact recipient image.
- Without a declared default action, primary click requests ordinary activation.
- An unprefixed declared action requires its original live client and emits
  directed version-1 `ActionInvoked(s,s,av)` (client loss never falls back to
  launch).
- For an installed source with an accepted D-Bus activation recipe, `app.NAME`
  removes exactly one `app.` prefix and calls
  `org.freedesktop.Application.ActivateAction` with one variant or an empty array.
  Registered sources, and installed recipes without D-Bus activation, refuse
  `app.*`.
- Fresh D-Bus activation starts only the service before pinning its exact unique
  owner, process, and executable. A one-use admission query precedes payload
  delivery; live signal delivery uses the same recipient guard. Changed owners
  or images, rejected policy, malformed replies, and unexpected descriptors
  refuse delivery; targets never transfer to a replacement recipient.

## Bounds, policy, and compatibility

- Limits: ID <=256 UTF-8 bytes; presentation <=256 title characters, <=2048 body
  characters, <=4 buttons plus an independent default action. Unknown
  properties still undergo whole-message bounds. Every attached or nested file
  descriptor (including in ignored properties) is refused.
- Targets preserve exact descriptor-free D-Bus types, each <=16 KiB wire
  encoding and <=16 KiB compact JSON, depth <=8, <=256 nodes. Normalized content
  must fit 48 KiB within the 64 KiB relay (individually valid targets can exceed
  the combined limit). Retained actions share <=32 records and <=256 KiB target
  JSON.
- Icons are inert symbolic names or decoded in-memory PNG pixels (<=1 MiB,
  <=16384 pixels, <=128 pixels/edge, fitted to 32 pixels; caller paths unread;
  unsupported/corrupt icons omitted). Unsupported: JPEG, SVG, image/sound FDs,
  markup, categories, button purposes, inline replies, custom sounds, and
  version-2 display hints.
- Shared DND, Alert/History-only/Off, and lock/capture privacy apply regardless
  of urgency; retained records cannot bypass Off or produce History-only alerts.

## Evidence and recurring costs

- Deterministic parser, lifetime, public-hub, generation, and private-bus
  fixtures cover scoped replacement, withdrawal, owner loss, revalidation, and
  exact-recipient handoff; controlled backend or injected broker facts do not
  prove production caller authentication.
- Content is session-only; no application or bus is kept alive solely for
  history, and idle history schedules no poll. One lazy source reader serves <=8
  pending ingress/click preparations with three-second admission deadlines.
- Active work and executable leases have bounded settlement wakes (a live helper
  polls every 50 ms only if its wake eventfd cannot be allocated). Executable
  hashing and registry reconciliation run on existing workers (<=16 GiB per
  retained image; worker failure leaves identity unavailable while preserving
  clients). Pending click rights and file pins are memory-only and end on
  generation teardown. These are design costs, not measured latency or memory
  results.

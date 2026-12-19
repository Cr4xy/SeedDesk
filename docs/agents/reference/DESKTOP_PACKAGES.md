# Desktop package owners

`seeddesk-desktop` retains the `seeddesk-desktop` generation executable and `seeddesk-session-bus-holder` helper executable. All packages below belong to the root Cargo workspace; none depends on the broker/controller, Mutator, workflow, privileged sources or the application workspace.

| Package | Current source ownership |
| --- | --- |
| `seeddesk-desktop` | Request loop, manifest, opaque state/checkpoint ordering, global input/protection arbitration, stateful shell surfaces and scene composition. |
| `seeddesk-portal-contract` | Helper/policy messages, notification parsing, NetworkMonitor snapshots, shortcut envelopes, MPRIS name grammar and bounded camera progress observations. |
| `seeddesk-portal-policy` | Background/camera authority and persistence reducer, retained NetworkMonitor subscriptions. |
| `seeddesk-portal-service` | Public D-Bus portal implementations, approved native camera/capture resources, camera-use watcher, appearance export/import, service identity and compatibility services. |
| `seeddesk-private-bus` | Private bus holder, service cooperation, media relays, native bus/daemon/process-group custody, terminal/autostart runners. |
| `seeddesk-storage-services` | GVfs, removable devices, udisks, network locations/server discovery and SSHFS. |
| `seeddesk-desktop-applications` | Installed program catalog, launch payloads, file views, dynamic-launcher store/namespace, native source preparation, associations and terminal preferences. |
| `seeddesk-window-policy` | Desktop/tiling models, content-fit and window placement/geometry decisions. |
| `seeddesk-desktop-input` | Accepted-keymap shortcut resolution, dwell reducer and keyboard-capture consent state. |
| `seeddesk-shell-paint` | One font/raster cache, active preedit geometry, bitmap/rectangle lowering and request measurement accumulator. |
| `seeddesk-shell-workspace` | Desktop directory reader and retained-list/epoch model. |
| `seeddesk-session-policy` | Keyring, polkit credentials/agent and fingerprint-reader adapter. |
| `seeddesk-shell-notifications` | Notification transport, authenticated admission and notification lifetime tracking. |
| `seeddesk-shell-accessibility` | Accessibility discovery and screen-reader transport. |
| `seeddesk-shell-capture` | Picture-saving worker and helper mode. |
| `seeddesk-shell-status` | Read-only network/Bluetooth/battery/tray facts, sound/media/theme audio, warnings, low-space, printing attention and removable-media observations. |

Shared pure scene builders/reference primitives live in `seeddesk-core` alongside its existing scene/protocol contracts; login-agent lookup uses Core's session owner. Generic capacity-one readers live in `seeddesk-wait`; dropping one still disconnects without joining a worker blocked on a filesystem. English source month labels use the existing locale formatting owner.

## Dependency and resource contracts

- The generation composes these owners. Portal policy depends on contracts, never portal service. Service depends on contracts, applications, input resolution and private bus. Storage depends on private bus; private bus does not import storage or dispatch its helper modes. The retained holder executable dispatches those modes before/after the same original bus-helper phases.
- `SessionBus` owns its child, process group, protected configuration, socket identity and cleanup. Storage holds that handle for its original lifetime and observes only socket/address/process identity through methods. Libraries never create another broker, seat, Wayland connection or canonical resource owner.
- Camera authority and keyboard-capture state are library types nested in the runtime's existing generation state; the runtime still authenticates broker facts, applies modal/protection policy, performs checkpoint writes and dispatches broker effects.
- Camera policy returns effects and borrowed lease claims without acquiring native resources. Window placement consumes finite output geometry. Warnings receive the accepted session home and a publication wake edge from the runtime. Request metrics, fonts and preedit ownership each have one implementation.
- Stateful scene/surface composition remains in the runtime; library interfaces do not move global hit testing, inventory ordering, capture completion routing, shutdown sequencing or reload/discard sequencing into an unrelated surface owner. Layout/drawing work must continue to honor [every display's refresh rate](DESIGN_PHILOSOPHY.md#every-displays-refresh-rate).
- `crates/seeddesk-desktop/family.json` declares package roles and allowed family directions. `tests/vm/test_desktop_package.py` uses the existing dependency walker to check normal, build, development, target-specific and aliased routes, including transitive paths and prohibited reverse edges.

## Test and build integration

- The binaries retain their target names. Owner-local tests compile and execute as library tests, while cross-domain and generation behavior tests stay in Desktop. Exact normal/features/exemption lists remain under `crates/seeddesk-desktop/test-lists/`. Registration validates each selected package's inventory; discovery never selects tests to execute.
- Library test build jobs compile both feature configurations. Package Clippy jobs select each library independently, so each library's development dependencies must declare its deterministic fixtures (another package's feature unification must not supply them accidentally). Every library has a formatting job, and the Desktop lane formats/checks the same explicit package set as `make fmt`.
- `test-support` exposes explicit fixtures, not automatic backend replacement; Desktop's `cfg(test)` adapters select per-thread observations, credential buffers, audio recordings and decoder subprocess entries. Merely unifying the feature never selects a fake service. Test-only markers remain detectable by production artifact checks; the generation and holder require the markers each actually links, and no production release enables these features.

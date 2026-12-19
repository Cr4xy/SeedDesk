# Shared application toolkit

`seeddesk-app-toolkit` (`seeddesk-app-commons` reexports it) is the compatibility facade reexporting lower crates' modules and macros under the names apps have always used, without the file browser. SeedDesk's own apps name the owners below directly:

| Package | Implementation |
| --- | --- |
| `seeddesk-app-toolkit` | Compatibility facade: exact reexports, `chooser`/`files`/`places`/`drag` kept beside the browser, document exit and printing cases through the real shell |
| `seeddesk-app-file-browser` | Browser/chooser UI, previews, places/devices, consent, historical remote policy, generation correlation, worker dispatch (only File Explorer depends on it) |
| `seeddesk-app-file-listing` | Entry observations, snapshots, query/selection/search, measurements, privacy withholding, single Explorer catalog |
| `seeddesk-app-file-ops` | Copy/move/delete, archive, permissions/properties/verification, Trash, recovery |
| `seeddesk-app-drawing` | Canvas, geometry, text/fonts/icons, palette/bevels, damage/motion, shown text, source/inventory primitives |
| `seeddesk-app-widgets` | Shared controls, command models, input handling, widget-specific theme factories |
| `seeddesk-app-layout` | Optional declarative layout layer: one tree of containers, shared controls, and app-drawn places for layout, painting, hit testing, focus, Point at... and inventory |
| `seeddesk-app-window` | Application/Desk/Shell/TestWindow, native input/clipboard routing, About, app calls, AT-SPI adaptation, notifications, tray |
| `seeddesk-app-media` | Picture codecs, admitted file readers, indexed scratch, PNG frame encoding |
| `seeddesk-app-documents` | Document flow, save ordering, recent/autosave/recovery, rich text, markup, character decoding; printing behind its `printing` feature |
| `seeddesk-app-services` | Session clients, D-Bus, file-question values, locale presentation and `Presented` message slot, keyring, associations, open/default applications, proxy clients, native share writes, size/count readouts, non-replacing file helpers (`files`) |
| `seeddesk-app-storage` | Saved documents, watches, homes/locks, finite owned work/processes, retirement worker, build identity, wake channels, journal lines, storage/memory admission, exit drains |

Existing crates: `seeddesk-app-ui` owns shared native values (file clipboard/URI formats, generic sort/search/paste values, menu declarations, window/input values, request allocator) beside its existing clipboard and leases; `seeddesk-filesystem` owns conservative path scheduling and exclusive rename; `seeddesk-locale` holds flat retained message parts.

**Dependency directions** (manifests also name lower APIs directly where used; normal, build, and development dependencies must follow these directions; all app packages remain independent workspaces under `crates/apps` with no root-workspace dependents):
- `Toolkit` -> `Window`, `Documents`
- `FileBrowser` -> `Window`, `Documents`, `FileOps`, `Listing` (nothing except File Explorer depends on `seeddesk-app-file-browser`)
- `Window`, `Layout`, `Documents` -> `Widgets` -> `Drawing`, `Services`
- `FileOps` -> `Listing`, `Services`; `Listing` -> `Drawing`, `Services`
- `Drawing` -> `Media`; `Media`, `Services`, `AppUI` -> `Storage`
- `seeddesk-app-network`, `seeddesk-app-layout`, and `seeddesk-control-ui` use lower owners directly, not Toolkit. `Storage` and `Services` draw nothing: a headless helper or app built on them alone links no window, font, or display crate.

**Invariants**:
- Reexports preserve exact Rust type and macro identity; the application graph compiles existing root/Core wire sources in `services` and reexports them through Toolkit.
- Single browser, control set, font/layout implementation, behavior clock, admission mechanism, and retirement worker. Palette and drawing bevel stay below widget factories; generic sort stays below both tables and file listings. Explorer catalog retains its `file-explorer` component identity and translations. Retained reports keep owned messages and opaque details.
- Toolkit retains consent and the complete historical projection fence (a current snapshot-to-native-object resolver is not a replacement after an unplug). File operations retain publication, cancellation, and recovery semantics; native helpers do not acquire broker or generation ownership.
- Storage drains finite cleanup after windows close. Documents retain recent/save/autosave orchestration and joins, and add their shutdown entry point to storage's drains when they first retain work; the native host waits for those drains after releasing application/window resources. The retirement worker remains separate and is never joined at shutdown.
- Each crate has an independent locked test workspace; cross-layer assertions run in their upper owner without reverse development dependencies. Printing's native input cases keep private print assertions in documents and use a small test-only driver implemented by the real headless window harness in Toolkit. Document exit cases run through the real shell in Toolkit. The withheld recent-reader case retains a real chooser in the file browser, where browser integration tests and the controls' style gallery live. Support features forward the same fixtures and deterministic hooks through the compatibility API.

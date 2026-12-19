# Pointer assistance

Contract across Settings, the shared Controls form (`crates/apps/seeddesk-control-ui/src/form_pointer_assist.rs`), the generation, and the broker's assisted-pointer service (`src/compositor/services/pointer_assist.rs`).

## Settings actions and state

- `seeddesk_ui::accessibility::service::Change` adds `Dwell { settings: DwellSettings }` and `DwellControl { control: DwellControl }`.
- `Aids` adds `dwell: DwellSettings` and `dwell_status: DwellStatus { paused: bool, phase: DwellPhase, next_action: DwellAction, remaining_ms: u32 }`.
- Phases: `off`, `paused`, `unavailable`, `move_to_arm`, `timing`, `awaiting_input`, `dragging`.

| ID | Effect |
| --- | --- |
| `dwell-on`, `dwell-off` | Explicit persistent enable/disable |
| `dwell-delay-600/1000/1500/2000` | Offered dwell ms (`DWELL_DELAY_CHOICES` in Settings model) |
| `dwell-radius-4/8/16` | Offered logical-px movement radius (`DWELL_RADIUS_CHOICES` in Settings model) |
| `dwell-primary`, `dwell-secondary`, `dwell-drag` | Next action selection |
| `dwell-pause`, `dwell-resume`, `dwell-cancel` | Transient session control |

- `DWELL_RESUME_CONTROL_ID` and `DWELL_CANCEL_CONTROL_ID` (UI `dwell.rs`): Accessibility's actual `FormPage` explicitly registers only these two row IDs as controller controls; labels and diagnostic nodes never authorize them, and other forms have no such classification by default.
- Defaults: off, 1000 ms, 8 logical px, primary click. Typed values normalize to the nearest offered choice. Secondary click and drag are one-shot. Session controls cannot enable an off aid and do not save preferences. Confirmed aid controls keep primary admission while an ordinary one-shot action is selected. Settings changes retire elapsed dwell and any assisted hold.
- `paused` records session policy independently of controller availability: if pause remains active with no adopted recovery map, `phase` is `unavailable` and `paused` stays true; Settings enables Resume from that explicit flag. Re-adoption restores `phase` `paused` without resuming or inheriting elapsed rest. Controller visibility uses raw reducer pause to avoid a visibility/status feedback loop.
- `remaining_ms` is an event/deadline snapshot with no periodic progress subscription; add no polling or recurring writes. The native page refresh path can query current state explicitly.

Example requests:

```json
{"service":"accessibility","version":1,"change":{"kind":"dwell","settings":{"on":true,"delay_ms":1000,"tolerance_px":8}}}
{"service":"accessibility","version":1,"change":{"kind":"dwell_control","control":{"kind":"pause"}}}
```

## Persistent pointer-only recovery controller

- A Settings Resume row alone is insufficient (the window can be obscured while ordinary targets are inert). The shell controller stays visible above ordinary content (including application windows and menus) and independently pointer-reachable while paused; protection hides/suspends it; it needs no keyboard or physical-button recovery step.
- The generation's [dwell runtime](../../../crates/seeddesk-desktop/src/desktop/dwell_runtime.rs) owns status, controller identity, and the adopted `DwellControllerMap`. [Scene composition](../../../crates/seeddesk-desktop/src/desktop/scene.rs) carries the candidate map from [`scene_dwell::push_dwell_controller`](../../../crates/seeddesk-desktop/src/desktop/scene_dwell.rs) in `SceneComposition.dwell_controller`. Scanout and capture candidates receive the controls; only the selected scanout map is adopted.
- `push_dwell_controller` asks `dwell_controller_surface(state)`, returning a retained identity only while dwell is enabled and paused, displays are on, pointer and keyboard both belong to the shell, routing is not local-only, and appearance is not settling; it creates no input authority. When present, the panel and Resume/Cancel buttons paint above ordinary windows/menus, exact button rectangles claim pointer input, and it returns `DwellControllerMap { identity, panel, resume, cancel }` in desktop logical coordinates; otherwise it returns `None` and draws nothing (no separate hit map).
- `publish_dwell_controller` accepts a map only if `panel` lies wholly on one output and both buttons are positive, non-overlapping, and inside `panel`.
- Painting must never call `publish_dwell_controller`. Composition also runs for cost-rung candidates, captures, and diagnostics, none of which may change the admitted target. `SceneComposition` metadata and `compose_desktop` -> `adopt_scene_dwell_controller` publish only the chosen standing composition after the cost ladder selects it. Adopting `None` retires the creation (a later controller is a distinct instance); protection rejects stale candidate metadata at this seam. Discarded candidates returning `None` cannot retire the currently adopted map; the painting-time visibility check creates no retirement side effect.
- Generation owns hit testing and target retention; broker owns fresh local-motion admission and validation; owner executes atomically after reconfirming the target. Only the exact current controller incarnation/control/rectangle can execute Resume or Cancel, also comparing context, original pointer position, and motion serial at result dispatch. Resume clears elapsed rest and requires new movement before ordinary dwell is armed; Cancel leaves ordinary targets paused.
- Adopted map supplies ordinary input: `ShellButtonTarget::DwellController` retains incarnation/control/rectangle press-to-release; the full panel region swallows ordinary presses (heading, hint, padding, gaps) and the point provider exposes it as a noninteractive panel; a replacement or protected release cannot activate it.
- Point provider publishes controls with IDs `dwell:<SurfaceIdentity>:resume/cancel`, consumed by existing inventory, `Super+B` ring (which treats the controller as the front ordinary surface, even over an open menu), and reader paths. Reader requests are reconfirmed by the existing engine and owner path; old incarnation IDs are refused; no diagnostic label grants dwell authority.
- Ordinary targets remain inert while paused. Native controller metadata is honored only for the broker-authenticated Settings application identity; foreign client labels, app-ID hints, and diagnostics cannot declare a controller.

## Input behavior and current support

- Move farther than the selected radius to arm a new rest; jitter inside that radius keeps one deadline; replaced/new controls cannot inherit elapsed dwell. After click, refusal, cancel, resume, or re-enable, move again before another admission; no repeat destructive click under a stationary pointer.
- Production producers: retained Start-menu launch rows/Menu button, bar/window-list/switcher window identities, free-window title-bar assisted move, standalone Controls forms, and Settings' participating `FormPage`s. Native custom pages and external surfaces default to unavailable. Native forms advertise primary click only; secondary click and cancellable native drag require an explicit owner implementation (no universal support is claimed).
- Assisted holds never enter physical button accounting, fabricate press serials, or use Mouse Keys' keypad-held primitive. Real presses, protection, generation/provider loss, and focus/device/map changes retire assisted authority. Cancel is a typed abort, never release/drop. The native owner reconfirms the complete published target in the same dispatch that calls its actual action handler. Assisted shell launch/focus uses the ordinary zero-physical-stamp path; physical-response activation authority remains unavailable to it.
- Current producers do not advertise Copy or acquire a clipboard serial from this path; `Clipboard::offer_payloads` refuses serial zero before Wayland publication. Any future Copy producer needs a separately agreed broker-issued assisted operation receipt and ordinary clipboard-policy admission.

## Tests

Deterministic reducer, native-owner, scene-adoption, and `HeadlessSession` tests cover rearming, stale targets, pause/controller-only recovery, protected input, physical takeover, keyboard/reader controls, and narrow/enlarged-text layouts.

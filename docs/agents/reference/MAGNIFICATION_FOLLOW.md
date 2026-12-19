# Magnification follow

Accessibility exposes `ZoomFollow::{Pointer, KeyboardFocus, TextCaret}` (`Pointer` default). Changing follow preserves zoom amount and on/off; existing zoom shortcuts and amount changes preserve follow.

## Ready actions and data

- Request via Settings' Accessibility relay: `seeddesk_ui::accessibility::service::Request::new(Some(Change::ZoomFollow { follow: ZoomFollow::TextCaret }))`. JSON:
  `{"service":"accessibility","version":1,"change":{"kind":"zoom_follow","follow":"text_caret"}}`
- `Reply::Current.aids` returns `zoom`, `zoom_percent`, `zoom_follow`, and live `zoom_tracking`.
- Accessibility page offers `Follow pointer` / `Follow keyboard focus` / `Follow text cursor` beside zoom controls. Its "Last checked" row shows the latest query/action reply without changing preferences or claiming a live subscription. Unread/unavailable service state disables all three choices; absent/offscreen current geometry keeps them available.

| Tracking | Actual state |
| --- | --- |
| `disabled` | Magnification is off; the follow choice remains remembered. |
| `pointer` | Pointer follow is selected; the viewport follows the pointer. |
| `following` | The current owner supplied a visible rectangle. |
| `unavailable` | The current owner supplies no eligible focus/caret geometry. Pointer magnification remains available. |
| `offscreen` | Target exists outside its visible source/output; never clamped onto another screen. Pointer magnification remains available. |

- [Settings model](../../../apps/settings/src/pages/accessibility/model.rs) uses the existing service relay: Refresh queries status without changing preferences (no status subscription or polling); follow selection sends only `Change::ZoomFollow`, and `Change::Zoom` changes only amount/on.
- Radio groups (`Row::in_group`): arrow keys choose the group's previous/next option and carry the keys with it, while Tab walks every row.
- Only explicit preference changes persist. Geometry updates contain no text and write no preferences. No timer, background tree scan, AT-SPI query, or recurring disk write.

## Sources and ownership

- `desktop/zoom_policy.rs` reads actual shell focus outline, settled shell text-input cursor, and `DesktopState.target_geometry`, setting a clipped rectangle on one output in `DesktopAppearance.zoom_anchor`. Largest actual output intersection wins (output order breaks ties). Rectangles wider/taller than the magnified view (`output size * 100 / percent`) crop from top-left (`leading_zoom_anchor`) so wide rows show their control/label rather than empty middle.
- Broker `Magnifier` centers this rectangle using the existing source grid, clamps the viewport to source edges, and leaves desktop input coordinates unchanged (in Focus/Caret follow, the pointer may sit outside the zoomed viewport; absolute touch/tablet coordinates still target unmagnified desktop space).
- Native caret: enabled `text-input-v3` field's committed cursor rectangle, independent of a running IME (pending ignored; focus loss, disable, destroy, and re-enable retire old rectangle). Placement uses actual window content-fit transforms and popup/subsurface offsets; top-level client geometry is clipped to visible content, wholly offscreen targets are not followed, and window presentation transforms apply before output selection.
- Native focus: Inspector edition >= 5 optionally observes the exact current native focus owner (`observe_target_geometry(enabled, observation)` starts/retires; `target_geometry` echoes token with increasing revision, stable control identity, availability, and local rectangle). Ended observations cannot return after the same surface regains focus; older providers are unsupported.
- `Application::focus_geometry` reads direct owner facts without collecting inventories: shared host supplies current `Field` geometry; `control-ui` supplies actual row, question choice, and date/time picker target. Settings answers from its search field, a question's focused answer, or the open page's `Page::focus_geometry` (form/tabbed pages from form focus; Sound, Appearance, Keyrings, and Account from own focus records; scrolled-out controls are offscreen). Native custom editors/controls can implement the owner hook to extend focus support; default is explicitly unavailable.
- External apps: Wayland carets use `text-input-v3` (no focus geometry inferred from window center or label). X11 carets use the X server's input-method bridge XIM spot in desktop coordinates, clipped to client area and a display. X11 apps giving XIM no spot, and other providers exposing no eligible rectangle, remain unavailable.
- `target_geometry.caret_sensitive` holds when the focused field declares password, PIN, sensitive, or hidden content type, the focused X server bridge has an active field, or any presented window declared `set_sensitive_input` (for external Asset Repository theme protection). `target_geometry.focused_caret_sensitive` narrows that check to the focused window/field itself, so an unfocused sensitive window elsewhere does not mark another window's caret sensitive. Secret fields expose no text and remain unavailable in caret mode without a composition cursor.
- Typing sparks (`desktop/typing_sparks.rs`) use the same caret, stay away while `focused_caret_sensitive` holds (and on `ScenePlane::Exclusive` or credential prompts), keep running across built-in bar notices, unfocused sensitive windows, and external-theme card/dialog pauses (with the streak counter avoiding visible bars and protected notice/dialog/OSK plates), request `observe_target_geometry` while on, and throw and count only a key after which the caret moves within 120 ms while the desktop is not animating the window.
- Lock screen preserves pointer magnification; keyboard focus can use an actual shell outline, and no lock caret is invented.

## Integration and validation

Deterministic tests cover preference defaults, real focus/caret sources, protection and owner retirement, output intersection, and changed-only transport. These do not establish toolkit interoperability or measured typing/idle cost.

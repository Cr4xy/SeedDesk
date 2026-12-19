# The bar's system status

The bar shows network, Bluetooth, output volume, microphone, keyboard, battery, and display status. Pressing a button opens its settings owner, never changes a device, and has no quick-settings panel. Only catalogue `wifi` and `bluetooth` quick actions ([DESKTOP_ACTIONS.md](DESKTOP_ACTIONS.md)) write via `system_status.rs`: `ask_for_radio` queues the wanted state and nudges the host thread over an eventfd to set NetworkManager's `WirelessEnabled` or every BlueZ adapter's `Powered`. Refusals log `system_status_switch_refused`; readings change only when the service's own signals say so.

## What each button reads, and where it leads

| Button | Reading | Destination |
| --- | --- | --- |
| Network | Connection, signal and networking state | Settings → Network |
| Bluetooth | Adapter, power and connected device | Settings → Bluetooth |
| Sound output | Volume and mute | Settings → Sound → Outputs, current device |
| Microphone | Recording activity and default-input mute | Settings → Sound → Inputs, current device |
| Keyboard | Effective layout or `IM` | Settings → Keyboard |
| Battery | Charge/charging, when present | Desktop settings → Power |
| Displays | Display mark | Desktop settings → Displays |

Tooltips and semantic inspection expose the same names and details.

## What is never claimed

- A network connection establishes Internet access only when NetworkManager's available, enabled connectivity check confirms it.
- Microphone mute and recording activity are separate facts; unknown activity never means nothing is recording. Output-monitor streams are not microphones; unknown sources remain unknown.
- The microphone dot takes the highest of three sources:
  1. **PulseAudio-compatible recording list**: held >= 3 s, delivered at once via the desktop doorbell; amber while the list may be out of date.
  2. **PipeWire graph** (desktop's watcher on PipeWire hosts): any link from a working `Audio/Source` or `Audio/Duplex` node (running, or idle with `node.pause-on-idle` present and neither `true` nor `1`) to a working `Stream/Input/Audio` reader makes the dot red. Any other working reader — or, once synced, a missing or unread reader, or a reader whose link vanished before its state arrived — makes it amber; every graph start stays >= 3 s and until read once.
  3. **Kernel `/proc/asound` ALSA capture check** (built-in and USB microphones): a program opening the sound device itself (without a listed recording) or an unrunnable kernel check makes the dot amber.
- No dot is drawn **only** when: the recording list reports no running microphone stream and holds no remembered recording or stale-list evidence (or nothing listens at its address), PipeWire's graph reports no microphone use and is not `Unavailable` on a PipeWire host, **and** `/proc/asound` reports every sound-card microphone closed.
- Amber dot appears while the desktop has no answer, the list may be out of date, PipeWire's graph reports an unlisted reader or is `Unavailable`/unseen on a PipeWire host, or the kernel reports an open sound-card microphone without a listed recording or cannot run. Because the sound server keeps a sound-card microphone open during its idle suspend timeout (~5 s after recording or login), that idle time is amber (continuously if idle suspend is disabled).
- Failed desktop process: the broker displays `"Microphone, camera and screen sharing can't be checked"` at the top of every screen (locked or not) because frozen picture signs may be out of date; while locked, a failed desktop's frozen lock screen is redrawn only to add that plate, never while `lock_required` is set before the lock screen has been answered.
- Recheck 4 upstream facts with each new PipeWire version: recordings list only under exact class `Stream/Input/Audio`; every link announces both node ids; an idle node stays in processing only if `node.pause-on-idle` is present and neither `true` nor `1`; and the Pulse interface server package starts with `"PulseAudio (on PipeWire "`.
- The dot does **not** cover: Bluetooth microphones outside both the sound server's list and PipeWire's graph, modules loaded into the sound server by a client, cameras/video capture (`/dev/video*`), a second hidden recording during an already listed red recording, openings < 1 s bypassing `/dev/snd` (e.g., root-created container device nodes or `/dev/dsp`), or raw USB access detaching the kernel sound driver.
- The lock screen shows `"Microphone in use"` and `"Camera in use"` while active, without program names; every question keeps these signs and the sharing signs in front of it. The microphone key changes only the current default input.

## Where the readings come from

The generation observes services independently of Settings. `sound.rs` subscribes to the Pulse-compatible server on one thread; `system_status.rs` shares one thread/system-bus connection for NetworkManager and BlueZ, coalescing rereads to at most once per 750 ms per service. Battery and effective XKB facts come from the broker; [Input methods](INPUT_METHODS.md) defines `IM` and engine availability.

All bars use one snapshot per UI request, except for the sound host's remembered recording evidence and the desktop's 3 s microphone-dot hold. Initial reads and service loss have explicit states; changes trigger coalesced rereads.

## Stable targets, narrow bars, and Settings activation

- Button widths depend on category, not changing values. Ordered right-to-left: clock, frame rate, status group, tray. New tray entries do not move status buttons. A category appearing/disappearing or a clock-width change makes the bar visibly inactive for 500 ms and cancels presses on replaced targets.
- When its overflow button fits, the complete group becomes one menu with the same readings/destinations; if even that button cannot fit, the group is hidden.
- Pressing a button reveals and focuses an existing Settings window (switching workspace if necessary), or starts one; presses during startup coalesce, and failed launches can be tried again. Background, clock, shortcut-configuration, and warning links use this same route.

## Asking an application to show one of its sections

The generation's authenticated `app_activation` relay addresses the actual application, not a claimed name. An app subscribes with `{"operation":"subscribe","service":"app_activation","version":1}` and receives `{"event":"ready","version":1}`; requests deliver `{"event":"show","version":1,"section":"inputs","device":"<identifier>"}` and wait up to 20 s for a launched window to subscribe. Accepted sections and page behavior are in [APP_SETTINGS.md](APP_SETTINGS.md#opened-on-a-page). Device identifiers are the service's own IDs, not list indexes; applications own their section UI.

Sound input **Test** meters that exact server/input until Stop, page departure, or service loss and never reconnects to another input. Output tests play a finite channel tone; supported channel gains are independent; Mono uses a server remap; Stereo restores only streams still on that output, preserving deliberate moves; unsupported operations report failure.

## Hardware keys

Brightness, Caps Lock, and microphone feedback share an overlay, renewed by another matching press:
- **Brightness**: reports the requested backlight result; host refusal uses the power notice.
- **Caps Lock**: reports actual XKB transitions (initial/new-keymap readings are silent).
- **Microphone mute**: waits for the sound server's result and names the input; a changed default has its own notice; failures and missing replies report failure.

Media keys (`media.rs`, `Pause/Break` excluded, duplicate button reports within 0.5 s coalesce) use MPRIS players on launched applications' buses:
- Play/pause pauses all playing players and remembers them; the next press resumes that exact set, or resumes paused players when no set is remembered. Track keys target playing players, then the remembered paused set.
- Separate Play resumes one exact successfully stopped player only while bus/owner and `Stopped`/`CanControl`/`CanPlay` still match and nothing is playing/paused; stopping > 1 player records no single resume target, and unrelated stopped players are never a fallback.
- A healthy generation replacement preserves the same-player remembered set; a press still being answered rejects the replacement and leaves the current generation active.
- Only confirmed pause/resume requests the theme's pause/resume sound (`cue.rs`), once; skip, stop, and failure are silent. Sounds use the current sound server/volume with no fallback server.
- Volume, brightness, microphone, and media keys also work at the lock screen; there the microphone key only mutes.

## Where this lives

- `crates/seeddesk-desktop/src/`: status layout (`desktop/status_bar.rs`) and navigation (`desktop/activation.rs`).
- `crates/seeddesk-shell-status/src/`: service observations (`system_status.rs`, `sound.rs`), MPRIS (`media.rs`), and cues (`cue.rs`).
- `apps/settings/src/activation.rs`: receives Settings sections.
- Broker keyboard facts supply Caps Lock; changing that protocol requires a session restart.

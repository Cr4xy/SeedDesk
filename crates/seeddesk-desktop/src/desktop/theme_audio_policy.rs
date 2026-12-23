//! Pauses ambient bed and keystrokes while locked, sleeping, or display-off (sound host handles
//! other apps). Keystroke audio only fires on broker-delivered window keys without
//! Ctrl/Alt/Super—never desktop/lock/password prompts—and only the key kind leaves, never the
//! character.

use super::*;
use seeddesk_core::desktop_protocol::{DisplayPower, KeyInputSource, ThemeSynthVoice};
use seeddesk_ui::appearance::theme::sounds::{Keystroke, SynthVoice, SynthWaveform};

pub(super) fn paused(state: &DesktopState) -> bool {
    let generation = generation_state(state);
    generation.locked()
        || state.power.lock_required
        || state.power.preparing
        || state.power.display_power != DisplayPower::On
}

pub(super) fn settle_theme_audio(state: &DesktopState) {
    crate::theme_audio::want(crate::theme_audio::Wanted {
        theme: seeddesk_ui::appearance::theme::current(),
        bed: seeddesk_ui::appearance::ambient_sounds(),
        typing: seeddesk_ui::appearance::typing_sounds(),
        paused: paused(state),
    });
    crate::theme_audio::allow_synth_voices(synth_voices_allowed(state));
}

/// Whether the voices of the theme's world module may be heard: never over the lock screen, a
/// password prompt or a dark screen, nor with Event sounds off.
fn synth_voices_allowed(state: &DesktopState) -> bool {
    !paused(state)
        && generation_state(state).authentication.is_none()
        && seeddesk_ui::appearance::event_sounds()
}

/// Plays what the theme's world module asked for, where it may be heard by now. A waveform this build does not know is left out.
pub(super) fn sound_synth_voices(state: &DesktopState, voices: &[ThemeSynthVoice]) {
    // Judged by today's wishes, not by whatever the previous request left behind.
    settle_theme_audio(state);
    if !synth_voices_allowed(state) {
        return;
    }
    let voices: Vec<SynthVoice> = voices
        .iter()
        .filter_map(|voice| {
            Some(SynthVoice {
                waveform: SynthWaveform::from_i32(i32::from(voice.waveform))?,
                frequency_hz: voice.frequency_hz,
                duration_ms: voice.duration_ms,
                gain: voice.gain,
                attack_ms: voice.attack_ms,
                decay_ms: voice.decay_ms,
                brightness: voice.brightness,
                pan: voice.pan,
            })
        })
        .collect();
    crate::theme_audio::play_synth_voices(&voices);
}

pub(super) fn typing_keystroke(key: &KeyPress, source: &KeyInputSource) -> Option<Keystroke> {
    if key.state != ShortcutKeyState::Pressed
        || key.broker_owned
        || key.remote
        || !matches!(source, KeyInputSource::Physical)
        || key.modifiers.ctrl
        || key.modifiers.alt
        || key.modifiers.logo
    {
        return None;
    }
    Some(match key.evdev_code {
        RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE => Keystroke::Enter,
        BACKSPACE_EVDEV_CODE | DELETE_EVDEV_CODE => Keystroke::Backspace,
        SPACE_EVDEV_CODE => Keystroke::Space,
        _ if key.text.is_some() => Keystroke::Ordinary,
        _ => return None,
    })
}

pub(super) fn sound_keystroke(
    state: &DesktopState,
    key: &KeyPress,
    source: &KeyInputSource,
    consumed: bool,
) {
    // The stream must know this request's wishes before it weighs the key:
    // the first key after Typing sounds is switched on is judged by them,
    // not by whatever the previous request left behind.
    settle_theme_audio(state);
    if consumed || !seeddesk_ui::appearance::typing_sounds() {
        return;
    }
    let Some(kind) = typing_keystroke(key, source) else {
        return;
    };
    if paused(state) || generation_state(state).authentication.is_some() {
        return;
    }
    crate::theme_audio::keystroke(kind);
}

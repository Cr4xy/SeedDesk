use super::*;

// Windows-style focus policy: only the program in use and desktop-tracked launches it started may
// take keyboard focus; other arrivals open behind, flash orange, and stay lit (arrival rules live
// in migration.rs; this module holds pending launches and flash timers).

/// How long a launch made for the active program keeps foreground eligibility while starting; past
/// this timeout, its arriving window opens behind like any unrequested arrival.
pub(super) const FOREGROUND_LAUNCH_MICROS: u64 = 20 * MICROS_PER_SECOND;

/// The most such launches waiting at once. A person asks for a handful at a
/// time; anything past this is not a person.
pub(super) const MAX_FOREGROUND_LAUNCHES: usize = 8;

/// Returns the theme's attention flash cadence (each flash alternates lit and normal halves); under
/// reduced motion or a theme without it, None means the button stays steadily lit.
pub(super) fn attention_flash() -> Option<seeddesk_ui::appearance::theme::motion::Flash> {
    seeddesk_ui::appearance::motion::running(|motion| motion.attention)
}

/// How many times a waiting window's button flashes under Original before it
/// stays lit, and how long each half and the whole of it last: the pace the
/// tests hold the desktop to, which Original's theme file writes.
#[cfg(test)]
pub(super) const ATTENTION_FLASHES: u64 = 7;
#[cfg(test)]
pub(super) const ATTENTION_FLASH_HALF_MICROS: u64 = 500_000;
#[cfg(test)]
pub(super) const ATTENTION_FLASH_MICROS: u64 = ATTENTION_FLASHES * 2 * ATTENTION_FLASH_HALF_MICROS;

/// One program this desktop started because the program the person is using
/// asked it to: File Explorer opening a file, **Open terminal here**, a
/// program named at SeedTerm's prompt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ForegroundLaunch {
    /// The registry entry the launch started, which is what its window is
    /// attributed to.
    pub(super) application_id: String,
    #[serde(default)]
    pub(super) launch_context: u64,
    pub(super) remaining_micros: u64,
}

/// Checks whether a service request comes from the program holding keyboard focus so its launches
/// may take foreground; background requests still start their target, but its window opens behind
/// like any other.
pub(super) fn service_request_is_in_use(
    state: &DesktopState,
    requester: DesktopApplicationInstance,
) -> bool {
    focused_window_place(state)
        .and_then(|place| state.windows.iter().find(|window| window.id == place))
        .and_then(|window| window.application_instance)
        == Some(requester)
}

pub(super) fn remember_service_launches(
    state: &mut DesktopState,
    request: u64,
    action: &DesktopAction,
) {
    let mut launched = Vec::new();
    collect_service_launches(action, request, &mut launched);
    if launched.is_empty() {
        return;
    }
    update_generation_state(state, |generation| {
        for (application_id, launch_context) in launched {
            if generation.foreground_launches.len() >= MAX_FOREGROUND_LAUNCHES {
                generation.foreground_launches.remove(0);
            }
            generation.foreground_launches.push(ForegroundLaunch {
                application_id,
                launch_context,
                remaining_micros: FOREGROUND_LAUNCH_MICROS,
            });
        }
    });
}

fn collect_service_launches(
    action: &DesktopAction,
    request: u64,
    launched: &mut Vec<(String, u64)>,
) {
    match action {
        // Activation tokens from a press expire before slow-starting apps redeem them, so still
        // track these launches.
        DesktopAction::LaunchApplication {
            application_id,
            activation_source:
                LaunchActivationSource::DesktopServiceRequest { request: source }
                | LaunchActivationSource::DesktopServiceRequestWithToken {
                    request: source, ..
                },
            launch_context,
            ..
        } if *source == request && *launch_context != 0 => {
            launched.push((application_id.clone(), *launch_context))
        }
        DesktopAction::Batch { actions } => {
            for action in actions {
                collect_service_launches(action, request, launched);
            }
        }
        _ => {}
    }
}

/// Whether the arriving window is the first window of a launch this desktop
/// made for the program in use, consuming that launch if it is.
pub(super) fn take_foreground_launch(state: &mut DesktopState, target: u64) -> bool {
    let Some((application_id, launch_context)) = state
        .windows
        .iter()
        .find(|window| window.id == target && window.arrival == WindowArrival::Launched)
        .and_then(|window| {
            window
                .application_id
                .clone()
                .map(|id| (id, window.launch_context))
        })
    else {
        return false;
    };
    let Some(index) = generation_state(state)
        .foreground_launches
        .iter()
        .position(|launch| {
            launch.launch_context != 0
                && launch.application_id == application_id
                && launch.launch_context == launch_context
        })
    else {
        return false;
    };
    update_generation_state(state, |generation| {
        generation.foreground_launches.remove(index);
    });
    true
}

pub(super) fn start_attention_flash(generation: &mut GenerationState, window: u64) {
    generation.attention_flash.entry(window).or_insert(0);
}

pub(super) fn advance_foreground(state: &mut DesktopState, elapsed_micros: u64) {
    let flash = attention_flash();
    {
        let generation = generation_state(state);
        let flashing = flash.is_some_and(|flash| {
            generation
                .attention_flash
                .values()
                .any(|elapsed| *elapsed < flash.micros())
        });
        if generation.foreground_launches.is_empty() && !flashing {
            return;
        }
    }
    update_generation_state(state, |generation| {
        generation.foreground_launches.retain_mut(|launch| {
            launch.remaining_micros = launch.remaining_micros.saturating_sub(elapsed_micros);
            launch.remaining_micros > 0
        });
        if let Some(flash) = flash {
            for elapsed in generation.attention_flash.values_mut() {
                *elapsed = elapsed.saturating_add(elapsed_micros).min(flash.micros());
            }
        }
    });
}

/// Keeps the flash state to the windows still waiting, and asks to be woken
/// for the next change of anything this module is timing.
pub(super) fn settle_foreground(state: &mut DesktopState) {
    let generation = generation_state(state);
    let stale = generation
        .attention_flash
        .keys()
        .any(|window| !generation.attention_windows.contains(window));
    if stale {
        update_generation_state(state, |generation| {
            let waiting = generation.attention_windows.clone();
            generation
                .attention_flash
                .retain(|window, _| waiting.contains(window));
        });
    }
    let generation = generation_state(state);
    let next_flip = attention_flash().and_then(|flash| {
        generation
            .attention_flash
            .values()
            .filter(|elapsed| **elapsed < flash.micros())
            .map(|elapsed| flash.half_micros() - elapsed % flash.half_micros())
            .min()
    });
    let next_expiry = generation
        .foreground_launches
        .iter()
        .map(|launch| launch.remaining_micros)
        .min();
    if let Some(wait) = next_flip.into_iter().chain(next_expiry).min() {
        request_wake(state, wait);
    }
}

/// Whether a waiting window's button is lit right now: during the lit half of
/// each flash, and for good once the flashing is over.
pub(super) fn attention_lit(generation: &GenerationState, window: u64) -> bool {
    let Some(flash) = attention_flash() else {
        return true;
    };
    let elapsed = generation
        .attention_flash
        .get(&window)
        .copied()
        .unwrap_or(flash.micros());
    elapsed >= flash.micros() || (elapsed / flash.half_micros()).is_multiple_of(2)
}

pub(super) fn validate_foreground(generation: &GenerationState) -> Result<()> {
    if generation.foreground_launches.len() > MAX_FOREGROUND_LAUNCHES
        || generation.attention_flash.len() > MAX_ATTENTION_WINDOWS
        || generation
            .attention_windows
            .iter()
            .collect::<BTreeSet<_>>()
            .len()
            != generation.attention_windows.len()
        || generation
            .foreground_launches
            .iter()
            .any(|launch| launch.application_id.is_empty() || launch.application_id.len() > 256)
    {
        bail!("window foreground state exceeds its bounds");
    }
    Ok(())
}

//! A cancellable, passive reading of buttons reserved by desktop gestures.
use seeddesk_app_services::desktop_service::{self, SubscriptionCancel};
use seeddesk_app_storage::owned_work::RunWorkers;
use serde::Deserialize;
use std::sync::{Arc, Mutex};

const REQUEST: &[u8] = br#"{"service":"pointer_buttons","version":1}"#;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reading {
    version: u32,
    buttons: [bool; 3],
}

fn decode(body: &[u8]) -> Option<[bool; 3]> {
    let reading = serde_json::from_slice::<Reading>(body).ok()?;
    (reading.version == 1).then_some(reading.buttons)
}

pub struct Monitor {
    latest: Arc<Mutex<Option<[bool; 3]>>>,
    _cancel: SubscriptionCancel,
}

impl Monitor {
    #[cfg(any(test, feature = "test-support"))]
    pub fn controlled() -> (Self, Arc<Mutex<Option<[bool; 3]>>>) {
        let (cancel, _) = desktop_service::subscription_pair();
        let latest = Arc::new(Mutex::new(None));
        (
            Self {
                latest: latest.clone(),
                _cancel: cancel,
            },
            latest,
        )
    }

    pub(super) fn start(workers: &RunWorkers) -> Option<Self> {
        // Unit windows never contact the desktop hosting the tests.
        if cfg!(test) || !desktop_service::advertised() {
            return None;
        }
        let (cancel, token) = desktop_service::subscription_pair();
        let latest = Arc::new(Mutex::new(None));
        let output = latest.clone();
        workers
            .spawn("mouse-button-readings", move || {
                if let Ok(mut subscription) = token.subscribe(REQUEST) {
                    while let Ok(body) = subscription.next_message() {
                        let Some(buttons) = decode(body) else {
                            break;
                        };
                        *output.lock().unwrap_or_else(|error| error.into_inner()) = Some(buttons);
                        seeddesk_settings_ui::wake::ring();
                    }
                }
                *output.lock().unwrap_or_else(|error| error.into_inner()) = Some([false; 3]);
                seeddesk_settings_ui::wake::ring();
            })
            .ok()?;
        Some(Self {
            latest,
            _cancel: cancel,
        })
    }

    pub(super) fn poll(&mut self) -> Option<[bool; 3]> {
        self.latest
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_readings_require_the_exact_version_and_three_states() {
        assert_eq!(
            decode(br#"{"version":1,"buttons":[true,true,false]}"#),
            Some([true, true, false])
        );
        for body in [
            br#"{"version":2,"buttons":[true,true,false]}"#.as_slice(),
            br#"{"version":1,"buttons":[true,false]}"#,
            br#"{"error":"unsupported"}"#,
        ] {
            assert_eq!(decode(body), None);
        }
    }
}

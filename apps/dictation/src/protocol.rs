//! Wire protocol between desktop and dictation helper: desktop owns all policy and session control.
//! Helper only reports model progress and transcribed words; it has no operation that reads or
//! sends a key.

use serde::{Deserialize, Serialize};

pub const SERVICE: &str = "dictation";
pub const VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelChoice {
    Fast,
    Balanced,
    Accurate,
}

impl ModelChoice {
    pub fn size(self) -> seeddesk_app_speech::models::Size {
        use seeddesk_app_speech::models::Size;
        match self {
            Self::Fast => Size::Fast,
            Self::Balanced => Size::Balanced,
            Self::Accurate => Size::Accurate,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    /// The watch is established: have this model ready.
    Run {
        model: ModelChoice,
    },
    /// The person chose another model, or asked to try the download again.
    Model {
        model: ModelChoice,
    },
    Listen {
        session: u64,
        language: String,
    },
    Stop {
        session: u64,
    },
    Cancel {
        session: u64,
    },
    /// Finish; delete the downloaded models first when `remove`.
    Quit {
        remove: bool,
    },
}

impl Event {
    pub fn read(bytes: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(bytes).map_err(|error| format!("not a dictation event: {error}"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ModelState {
    Downloading { done: u64, total: u64 },
    Ready,
    Failed { problem: ModelProblem },
}

pub use seeddesk_app_speech::store::ModelProblem;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionProblem {
    Microphone,
    Recognition,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum Report {
    Watch {
        service: &'static str,
        version: u32,
    },
    Model {
        service: &'static str,
        version: u32,
        model: ModelState,
    },
    /// Recording reached the two-minute ceiling and closed the microphone;
    /// transcription of what was captured is now under way.
    LimitReached {
        service: &'static str,
        version: u32,
        session: u64,
    },
    Heard {
        service: &'static str,
        version: u32,
        session: u64,
        text: String,
    },
    Failed {
        service: &'static str,
        version: u32,
        session: u64,
        problem: SessionProblem,
    },
}

impl Report {
    pub fn watch() -> Self {
        Self::Watch {
            service: SERVICE,
            version: VERSION,
        }
    }

    pub fn model(model: ModelState) -> Self {
        Self::Model {
            service: SERVICE,
            version: VERSION,
            model,
        }
    }

    pub fn limit_reached(session: u64) -> Self {
        Self::LimitReached {
            service: SERVICE,
            version: VERSION,
            session,
        }
    }

    pub fn heard(session: u64, text: String) -> Self {
        Self::Heard {
            service: SERVICE,
            version: VERSION,
            session,
            text,
        }
    }

    pub fn failed(session: u64, problem: SessionProblem) -> Self {
        Self::Failed {
            service: SERVICE,
            version: VERSION,
            session,
            problem,
        }
    }

    pub fn body(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("a dictation report")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_event_the_desktop_sends_is_read() {
        assert_eq!(
            Event::read(br#"{"event":"run","model":"balanced"}"#),
            Ok(Event::Run {
                model: ModelChoice::Balanced
            })
        );
        assert_eq!(
            Event::read(br#"{"event":"listen","session":3,"language":"de"}"#),
            Ok(Event::Listen {
                session: 3,
                language: "de".into()
            })
        );
        assert_eq!(
            Event::read(br#"{"event":"quit","remove":true}"#),
            Ok(Event::Quit { remove: true })
        );
        assert!(Event::read(br#"{"event":"type_keys","keys":"rm"}"#).is_err());
        assert!(Event::read(br#"{"event":"stop","session":1,"extra":1}"#).is_err());
    }

    #[test]
    fn reports_are_the_desktops_vocabulary() {
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&Report::watch().body()).unwrap(),
            serde_json::json!({"operation":"watch","service":"dictation","version":1})
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(
                &Report::model(ModelState::Downloading { done: 1, total: 2 }).body()
            )
            .unwrap(),
            serde_json::json!({"operation":"model","service":"dictation","version":1,
                               "model":{"state":"downloading","done":1,"total":2}})
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&Report::limit_reached(4).body()).unwrap(),
            serde_json::json!({"operation":"limit_reached","service":"dictation","version":1,
                               "session":4})
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(
                &Report::failed(4, SessionProblem::Microphone).body()
            )
            .unwrap(),
            serde_json::json!({"operation":"failed","service":"dictation","version":1,
                               "session":4,"problem":"microphone"})
        );
    }
}

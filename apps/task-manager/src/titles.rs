//! The names the catalog gives SeedDesk's applications.
//!
//! The frame-stall wire and the broker's own measurements name an application
//! by its catalog identifier alone, which is what keeps them content-free. The
//! window asks the desktop once, off its own thread, which title each
//! identifier stands for, and names a row by its identifier's words until the
//! answer arrives, or for a program the catalog does not list.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use serde::Deserialize;

const REQUEST: &[u8] = br#"{"service":"application_titles","version":1}"#;
/// More than the catalog may ever list, and a stop for an answer that is not
/// the catalog at all.
const MAX_TITLES: usize = 256;
const MAX_TITLE_CHARS: usize = 120;

fn learned() -> &'static Mutex<BTreeMap<String, String>> {
    static TITLES: OnceLock<Mutex<BTreeMap<String, String>>> = OnceLock::new();
    TITLES.get_or_init(Mutex::default)
}

pub fn title(application: &str) -> Option<String> {
    learned().lock().ok()?.get(application).cloned()
}

/// Ask the desktop for every catalog title, without holding the window up.
/// No answer leaves every row named by its identifier's words.
pub fn ask_in_background() {
    let _ = std::thread::Builder::new()
        .name("application-titles".to_owned())
        .spawn(|| {
            if let Some(titles) = seeddesk_app_services::desktop_service::call_for_answer(REQUEST)
                .ok()
                .and_then(|answer| parse(&answer))
            {
                learn(titles);
            }
        });
}

fn learn(titles: BTreeMap<String, String>) {
    if let Ok(mut learned) = learned().lock() {
        *learned = titles;
    }
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum Reply {
    ApplicationTitles {
        version: u32,
        titles: BTreeMap<String, String>,
    },
}

fn parse(answer: &[u8]) -> Option<BTreeMap<String, String>> {
    let Reply::ApplicationTitles { version, titles } = serde_json::from_slice(answer).ok()?;
    (version == 1
        && titles.len() <= MAX_TITLES
        && titles.iter().all(|(application, title)| {
            seeddesk_app_ui::stall::ApplicationId::new(application).is_some()
                && !title.trim().is_empty()
                && title.chars().count() <= MAX_TITLE_CHARS
                && !title.chars().any(char::is_control)
        }))
    .then_some(titles)
}

#[cfg(test)]
pub fn hold(titles: &[(&str, &str)]) {
    learn(
        titles
            .iter()
            .map(|(application, title)| ((*application).to_owned(), (*title).to_owned()))
            .collect(),
    );
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn only_a_whole_bounded_answer_names_anything() {
        let titles = parse(
            br#"{"result":"application_titles","version":1,"titles":{"seedterm":"SeedTerm"}}"#,
        )
        .expect("an answer");
        assert_eq!(titles["seedterm"], "SeedTerm");
        for refused in [
            br#"{"result":"application_titles","version":2,"titles":{}}"#.as_slice(),
            br#"{"result":"unavailable","version":1,"reason":"No."}"#,
            br#"{"result":"application_titles","version":1,"titles":{"Seed Term":"SeedTerm"}}"#,
            br#"{"result":"application_titles","version":1,"titles":{"seedterm":" "}}"#,
            br#"{"result":"application_titles","version":1,"titles":{"seedterm":"Seed\nTerm"}}"#,
            b"not an answer",
        ] {
            assert!(
                parse(refused).is_none(),
                "{}",
                String::from_utf8_lossy(refused)
            );
        }
    }
}

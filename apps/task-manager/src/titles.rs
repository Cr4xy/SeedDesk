//! The names the catalog gives SeedDesk's applications.
//!
//! The frame-stall wire and the broker's own measurements name an application
//! by its catalog identifier alone, which is what keeps them content-free. The
//! window asks the desktop once, off its own thread, which title each
//! identifier stands for, and names a row by its identifier's words until the
//! answer arrives, or for a program the catalog does not list.

use std::collections::BTreeMap;
use std::path::{Component, Path};
use std::sync::{Arc, Mutex, OnceLock};

use serde::Deserialize;

use crate::system::Process;

const REQUEST: &[u8] = br#"{"service":"application_titles","version":1}"#;
/// More than the catalog may ever list, and a stop for an answer that is not
/// the catalog at all.
const MAX_TITLES: usize = 256;
const MAX_TITLE_CHARS: usize = 120;

/// Every title by the catalog identifier it belongs to.
pub type Titles = Arc<BTreeMap<String, String>>;

fn learned() -> &'static Mutex<Titles> {
    static TITLES: OnceLock<Mutex<Titles>> = OnceLock::new();
    TITLES.get_or_init(Mutex::default)
}

pub fn title(application: &str) -> Option<String> {
    learned().lock().ok()?.get(application).cloned()
}

/// SeedDesk runs a catalog app as the program `app-<identifier>`, and the ones
/// it brings itself, such as its Mutator, under their bare identifiers beside
/// those. A program of the same bare name from anywhere else is not the app.
pub fn of_process<'a>(titles: &'a Titles, process: &Process) -> Option<&'a str> {
    if titles.is_empty() {
        return None;
    }
    let identifier = process.name.strip_prefix("app-").or_else(|| {
        let program = Path::new(process.command.split(' ').next()?);
        program
            .components()
            .any(|part| part == Component::Normal("active-applications".as_ref()))
            .then_some(process.name.as_str())
    })?;
    titles.get(identifier).map(String::as_str)
}

/// Ask the desktop for every catalog title, without holding the window up, and
/// hand them to `answer`. No answer leaves every row named as it was, and
/// drops `answer` uncalled.
pub fn ask_in_background(answer: impl FnOnce(Titles) + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("application-titles".to_owned())
        .spawn(|| {
            if let Some(titles) = seeddesk_app_services::desktop_service::call_for_answer(REQUEST)
                .ok()
                .and_then(|answer| parse(&answer))
                .map(Titles::new)
            {
                learn(titles.clone());
                answer(titles);
            }
        });
}

fn learn(titles: Titles) {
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
pub fn titles(titles: &[(&str, &str)]) -> Titles {
    Titles::new(
        titles
            .iter()
            .map(|(application, title)| ((*application).to_owned(), (*title).to_owned()))
            .collect(),
    )
}

#[cfg(test)]
pub fn hold(held: &[(&str, &str)]) {
    learn(titles(held));
}

#[cfg(test)]
mod tests {
    use super::{of_process, parse, titles};
    use crate::system::Process;

    #[test]
    fn a_program_is_an_app_by_the_name_seeddesk_runs_it_under() {
        let titles = titles(&[
            ("calculator", "Calculator"),
            ("mutator", "SeedDesk Mutator"),
        ]);
        let process = |name: &str, command: &str| Process {
            name: name.to_owned(),
            command: command.to_owned(),
            ..Process::default()
        };
        const ACTIVE: &str = "/run/seeddesk/active-applications/generation-1";
        for (name, command, title) in [
            (
                "app-calculator",
                format!("{ACTIVE}/app-calculator --new"),
                Some("Calculator"),
            ),
            (
                "mutator",
                format!("{ACTIVE}/mutator"),
                Some("SeedDesk Mutator"),
            ),
            ("calculator", "/usr/bin/calculator".to_owned(), None),
            ("app-unknown", format!("{ACTIVE}/app-unknown"), None),
            ("mutator", String::new(), None),
        ] {
            assert_eq!(
                of_process(&titles, &process(name, &command)),
                title,
                "{name} {command}"
            );
        }
        assert_eq!(
            of_process(&super::Titles::default(), &process("app-calculator", "")),
            None
        );
    }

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

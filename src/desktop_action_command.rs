//! `seeddesk-action`: the desktop's actions as a command.
//!
//! Start and the shortcut editor offer one catalogue of things the desktop can
//! do — open a place in Settings, arrange a window, lock the screen, run one of
//! the person's own commands. This is the same catalogue for a script or a
//! terminal. The catalogue and every decision about running an entry belong to
//! the desktop generation; this side only carries one request over SeedDesk's
//! credential-bearing desktop-service relay and prints the answer, so a new
//! action needs no new command and no restart.
//!
//! The broker executable answers to this name when it is started through a
//! link called [`COMMAND_NAME`], which every application's `PATH` holds. It
//! never starts or touches the compositor in this mode.

use std::{
    ffi::{OsStr, OsString},
    io::Write,
    path::Path,
    time::Duration,
};

use anyhow::Result;
use serde::Deserialize;

/// The file name the broker executable is started through to act as this
/// command.
pub const COMMAND_NAME: &str = "seeddesk-action";
pub const SERVICE: &str = "desktop_actions";
pub const VERSION: u32 = 1;
/// Long enough for a desktop that is busy drawing, short enough that a script
/// waiting on a desktop that is not there gives up while somebody still cares.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

const USAGE: &str = "\
Usage: seeddesk-action list [--json]
       seeddesk-action run ID

list      Shows every action SeedDesk's Start menu and shortcuts offer:
          its ID, name, where it belongs and its shortcut, separated by tabs.
--json    Shows the same list as JSON.
run ID    Runs the action with that ID.
";
const NOT_ANSWERING: &str = "SeedDesk is not answering. Is this running inside a SeedDesk session?";
const NOT_UNDERSTOOD: &str =
    "This SeedDesk does not understand seeddesk-action yet. Restart SeedDesk.";

#[must_use]
pub fn invoked_as(program: &OsStr) -> bool {
    Path::new(program).file_name() == Some(OsStr::new(COMMAND_NAME))
}

/// Run the command with `arguments` (the program name excluded) against the
/// running desktop, returning the process exit status.
#[must_use]
pub fn run(arguments: &[OsString]) -> i32 {
    let socket = crate::desktop_service::socket_path(unsafe { libc::getuid() });
    run_with(
        arguments,
        |body| crate::desktop_service::call(&socket, body, None, None, CALL_TIMEOUT),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
    )
}

#[derive(Debug, PartialEq, Eq)]
enum Request {
    Help,
    List { json: bool },
    Run(String),
}

fn parse(arguments: &[OsString]) -> Option<Request> {
    let arguments = arguments
        .iter()
        .map(|argument| argument.to_str())
        .collect::<Option<Vec<_>>>()?;
    match arguments.as_slice() {
        [] | ["help" | "--help" | "-h"] => Some(Request::Help),
        ["list"] => Some(Request::List { json: false }),
        ["list", "--json"] => Some(Request::List { json: true }),
        ["run", id] if !id.is_empty() => Some(Request::Run((*id).to_owned())),
        _ => None,
    }
}

/// Only the version is read before it is known to be this one; everything
/// else in a reply is read as that version states it.
#[derive(Deserialize)]
struct Versioned {
    version: u32,
}

#[derive(Deserialize)]
struct ListReply {
    actions: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct Action {
    id: String,
    name: String,
    place: String,
    #[serde(default)]
    shortcut: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum RunReply {
    Done,
    Refused { reason: String },
}

fn run_with(
    arguments: &[OsString],
    mut call: impl FnMut(&[u8]) -> Result<Vec<u8>>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let Some(request) = parse(arguments) else {
        let _ = err.write_all(USAGE.as_bytes());
        return 2;
    };
    let body = match &request {
        Request::Help => {
            let _ = out.write_all(USAGE.as_bytes());
            return 0;
        }
        Request::List { .. } => {
            serde_json::json!({"service": SERVICE, "version": VERSION, "operation": "list"})
        }
        Request::Run(id) => serde_json::json!({
            "service": SERVICE, "version": VERSION, "operation": "run", "id": id,
        }),
    };
    let Ok(answer) = call(&serde_json::to_vec(&body).expect("a small JSON request")) else {
        let _ = writeln!(err, "{NOT_ANSWERING}");
        return 1;
    };
    let understood =
        serde_json::from_slice::<Versioned>(&answer).is_ok_and(|reply| reply.version == VERSION);
    let result = match request {
        Request::Help => unreachable!(),
        Request::List { json } => understood
            .then(|| serde_json::from_slice::<ListReply>(&answer).ok())
            .flatten()
            .and_then(|reply| print_list(reply.actions, json, out)),
        Request::Run(_) => understood
            .then(|| serde_json::from_slice::<RunReply>(&answer).ok())
            .flatten()
            .map(|reply| match reply {
                RunReply::Done => 0,
                RunReply::Refused { reason } => {
                    let _ = writeln!(err, "{}", one_line(&reason));
                    1
                }
            }),
    };
    result.unwrap_or_else(|| {
        let _ = writeln!(err, "{NOT_UNDERSTOOD}");
        1
    })
}

/// The list as the desktop gave it, or one tab-separated line per action.
/// `None` when an entry is missing what every entry states.
fn print_list(actions: Vec<serde_json::Value>, json: bool, out: &mut impl Write) -> Option<i32> {
    if json {
        let mut text = serde_json::to_string_pretty(&actions).ok()?;
        text.push('\n');
        let _ = out.write_all(text.as_bytes());
        return Some(0);
    }
    let mut text = String::new();
    for action in actions {
        let action = serde_json::from_value::<Action>(action).ok()?;
        let mut fields = vec![action.id, action.name, action.place];
        fields.extend(action.shortcut);
        let line = fields
            .iter()
            .map(|field| one_line(field))
            .collect::<Vec<_>>()
            .join("\t");
        text.push_str(&line);
        text.push('\n');
    }
    let _ = out.write_all(text.as_bytes());
    Some(0)
}

/// A field a line-and-tab reader can rely on: a name can hold anything, so a
/// tab or a line break inside one becomes a space rather than a new field.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(parts: &[&str]) -> Vec<OsString> {
        parts.iter().map(OsString::from).collect()
    }

    fn against(parts: &[&str], answer: Option<&str>) -> (i32, Vec<String>, String, String) {
        let mut asked = Vec::new();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let status = run_with(
            &arguments(parts),
            |body| {
                asked.push(String::from_utf8(body.to_vec()).unwrap());
                answer
                    .map(|answer| answer.as_bytes().to_vec())
                    .ok_or_else(|| anyhow::anyhow!("no desktop"))
            },
            &mut out,
            &mut err,
        );
        (
            status,
            asked,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[test]
    fn only_the_command_name_selects_the_action_command() {
        assert!(invoked_as(OsStr::new("seeddesk-action")));
        assert!(invoked_as(OsStr::new(
            "/run/seeddesk/launches/1/seeddesk-commands/seeddesk-action"
        )));
        assert!(!invoked_as(OsStr::new("seeddesk")));
        assert!(!invoked_as(OsStr::new("/usr/bin/seeddesk-action-old")));
        assert!(!invoked_as(OsStr::new("")));
    }

    #[test]
    fn help_and_bad_usage_never_reach_the_desktop() {
        for parts in [&[][..], &["help"], &["--help"], &["-h"]] {
            let (status, asked, out, err) = against(parts, None);
            assert_eq!((status, asked.len(), err.as_str()), (0, 0, ""));
            assert!(out.starts_with("Usage: seeddesk-action"));
        }
        for parts in [
            &["run"][..],
            &["run", ""],
            &["run", "lock", "extra"],
            &["list", "--yaml"],
            &["list", "--json", "extra"],
            &["start"],
        ] {
            let (status, asked, out, err) = against(parts, None);
            assert_eq!((status, asked.len(), out.as_str()), (2, 0, ""), "{parts:?}");
            assert!(err.starts_with("Usage: seeddesk-action"));
        }
    }

    #[test]
    fn list_prints_one_tab_separated_line_per_action() {
        let answer = r#"{"version":1,"actions":[
            {"id":"lock","name":"Lock desktop","place":"Desktop","shortcut":"Super+L"},
            {"id":"place-settings--keyboard","name":"Key\tboard","place":"Settings","shortcut":null,"future":1}
        ]}"#;
        let (status, asked, out, err) = against(&["list"], Some(answer));
        assert_eq!(status, 0, "{err}");
        assert_eq!(
            asked,
            [r#"{"operation":"list","service":"desktop_actions","version":1}"#]
        );
        assert_eq!(
            out,
            "lock\tLock desktop\tDesktop\tSuper+L\nplace-settings--keyboard\tKey board\tSettings\n"
        );
    }

    #[test]
    fn json_list_keeps_what_the_desktop_said() {
        let answer = r#"{"version":1,"actions":[{"id":"lock","name":"Lock","place":"Desktop","later":true}]}"#;
        let (status, _, out, _) = against(&["list", "--json"], Some(answer));
        assert_eq!(status, 0);
        let printed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            printed,
            serde_json::json!([{"id":"lock","name":"Lock","place":"Desktop","later":true}])
        );
    }

    #[test]
    fn run_names_the_action_and_reports_a_refusal_in_the_desktops_words() {
        let (status, asked, out, err) =
            against(&["run", "lock"], Some(r#"{"version":1,"result":"done"}"#));
        assert_eq!((status, out.as_str(), err.as_str()), (0, "", ""));
        assert_eq!(
            asked,
            [r#"{"id":"lock","operation":"run","service":"desktop_actions","version":1}"#]
        );
        let (status, _, _, err) = against(
            &["run", "nothing"],
            Some(
                r#"{"version":1,"result":"refused","reason":"There is no action called nothing."}"#,
            ),
        );
        assert_eq!(
            (status, err.as_str()),
            (1, "There is no action called nothing.\n")
        );
    }

    #[test]
    fn a_missing_or_different_desktop_is_said_plainly() {
        let (status, _, _, err) = against(&["list"], None);
        assert_eq!((status, err.trim_end()), (1, NOT_ANSWERING));
        for answer in [
            r#"{"version":2,"actions":[]}"#,
            "not json",
            r#"{"version":1}"#,
            r#"{"version":1,"actions":[{"id":"lock"}]}"#,
            r#"{"version":1,"result":"maybe"}"#,
        ] {
            let parts: &[&str] = if answer.contains("result") {
                &["run", "lock"]
            } else {
                &["list"]
            };
            let (status, _, out, err) = against(parts, Some(answer));
            assert_eq!(
                (status, out.as_str(), err.trim_end()),
                (1, "", NOT_UNDERSTOOD),
                "{answer}"
            );
        }
    }
}

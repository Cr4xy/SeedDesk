//! Open Terminal Here and typed cmd both name SeedTerm via the desktop's Open with... request (with
//! exact directory bytes) so the desktop owns the launch rather than File Explorer spawning an
//! untracked child. xdg-terminals.list never overrides File Explorer.

use std::path::Path;

use crate::associations::DIRECTORY_TYPE;
use crate::open_with::{Program, ProgramKind, Resource};

const SEEDTERM_APPLICATION_ID: &str = "seedterm";

pub fn open_seedterm(path: &Path) -> Result<String, String> {
    open_seedterm_with(path, crate::desktop_service::call)
}

fn open_seedterm_with(
    path: &Path,
    call: impl FnOnce(&[u8]) -> Result<Vec<u8>, String>,
) -> Result<String, String> {
    let seedterm = Program {
        kind: ProgramKind::App,
        program: SEEDTERM_APPLICATION_ID.to_owned(),
        name: "SeedTerm".to_owned(),
        detail: String::new(),
        claims: false,
        takes_file: true,
        default: false,
    };
    let opened = crate::open_with::open_resource_with(
        Resource::File(path),
        DIRECTORY_TYPE,
        &seedterm,
        false,
        call,
    )?;
    if opened.took_file {
        Ok(opened.application)
    } else {
        Err(format!(
            "{} opened in its usual folder because SeedDesk could not start it in this one.",
            opened.application
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::ffi::OsString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;

    use super::*;

    fn opened(took_file: bool) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "result": "opened",
            "version": 1,
            "application": "SeedTerm",
            "took_file": took_file,
        }))
        .expect("a reply")
    }

    #[test]
    fn seedterm_is_asked_for_by_name_with_the_exact_folder() {
        let path = PathBuf::from(OsString::from_vec(b"/home/person/caf\xe9 project".to_vec()));
        let seen = RefCell::new(None);
        let application = open_seedterm_with(&path, |body| {
            *seen.borrow_mut() = Some(serde_json::from_slice::<serde_json::Value>(body).unwrap());
            Ok(opened(true))
        })
        .unwrap();
        assert_eq!(application, "SeedTerm");
        let request = seen.into_inner().expect("one request");
        assert_eq!(request["service"], "open_with");
        assert_eq!(request["operation"], "open");
        assert_eq!(request["kind"], "app");
        assert_eq!(request["program"], SEEDTERM_APPLICATION_ID);
        assert_eq!(request["mime_type"], DIRECTORY_TYPE);
        assert!(request.get("uri").is_none(), "{request}");
        let crossed = request["path"]
            .as_array()
            .expect("path bytes")
            .iter()
            .map(|byte| byte.as_u64().expect("one byte") as u8)
            .collect::<Vec<_>>();
        assert_eq!(crossed, path.as_os_str().as_bytes());
    }

    #[test]
    fn seedterm_started_without_the_folder_is_not_reported_as_opened_here() {
        let error =
            open_seedterm_with(Path::new("/home/person"), |_| Ok(opened(false))).unwrap_err();
        assert!(
            error.starts_with("SeedTerm opened in its usual folder"),
            "{error}"
        );
    }

    #[test]
    fn a_desktop_refusal_to_start_seedterm_is_said_in_its_own_words() {
        let reason = "That SeedDesk app is no longer available.";
        let error = open_seedterm_with(Path::new("/home/person"), |_| {
            Ok(serde_json::to_vec(&serde_json::json!({
                "result": "unavailable",
                "version": 1,
                "reason": reason,
            }))
            .expect("a reply"))
        })
        .unwrap_err();
        assert_eq!(error, reason);
    }
}

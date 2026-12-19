//! Exposes SeedDesk repository apps via private symlinks on shell PATH only; invoked links send the
//! catalog ID over the desktop-service relay so the launched window gets its own immutable
//! identity, runtime, bus, and lifetime instead of becoming a terminal child.

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};

use seeddesk_app_services::desktop_service::{self, NoAnswer};
use serde::{Deserialize, Serialize};

/// Env var proves an invoked link came from SeedTerm's private dir rather than a renamed binary.
pub const COMMAND_DIRECTORY_ENV: &str = "SEEDTERM_APPLICATION_COMMANDS";

const COMMAND_DIRECTORY_NAME: &str = "seedterm-application-commands";
const LAUNCHER_SERVICE: &str = "application_launcher";
const LAUNCHER_SERVICE_VERSION: u32 = 1;
const MAX_APPLICATIONS: usize = 48;
const MAX_APPLICATION_ID_BYTES: usize = 48;
/// A startup draft is one editable shell line, never terminal input with a
/// submission embedded in it. The desktop's current draft is much shorter;
/// this bound keeps a future reply from turning startup into bulk storage.
const MAX_STARTUP_DRAFT_BYTES: usize = 1024;

pub struct Startup {
    pub application_commands: Option<PathBuf>,
    pub draft: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum LauncherRequest<'a> {
    Prepare {
        service: &'static str,
        version: u32,
    },
    List {
        service: &'static str,
        version: u32,
    },
    Launch {
        service: &'static str,
        version: u32,
        application: &'a str,
    },
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum LauncherReply {
    Prepared {
        version: u32,
        applications: Vec<String>,
        draft: Option<String>,
    },
    Applications {
        version: u32,
        applications: Vec<String>,
    },
    Launched {
        version: u32,
        application: String,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

pub fn prepare() -> Result<Startup, String> {
    if !desktop_service::advertised() {
        return Ok(Startup {
            application_commands: None,
            draft: None,
        });
    }
    let (applications, draft) = startup()?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "SeedDesk did not give SeedTerm a runtime directory".to_owned())?;
    if !runtime.is_absolute() {
        return Err("SeedDesk gave SeedTerm an invalid runtime directory".to_owned());
    }
    let executable = std::env::current_exe()
        .map_err(|error| format!("SeedTerm could not locate its executable: {error}"))?;
    let application_commands = prepare_in(&runtime, &executable, &applications)?;
    Ok(Startup {
        application_commands: Some(application_commands),
        draft,
    })
}

fn prepare_in(
    runtime: &Path,
    executable: &Path,
    applications: &[String],
) -> Result<PathBuf, String> {
    let metadata = fs::symlink_metadata(executable)
        .map_err(|error| format!("SeedTerm could not inspect its executable: {error}"))?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return Err("SeedTerm's executable is not a regular executable file".to_owned());
    }
    let directory = runtime.join(COMMAND_DIRECTORY_NAME);
    fs::create_dir(&directory).map_err(|error| {
        format!("SeedTerm could not create its private application commands: {error}")
    })?;
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).map_err(|error| {
        format!("SeedTerm could not protect its private application commands: {error}")
    })?;
    for application in applications {
        symlink(executable, directory.join(application)).map_err(|error| {
            format!("SeedTerm could not prepare its {application} command: {error}")
        })?;
    }
    Ok(directory)
}

pub fn invoked_application() -> Option<String> {
    let directory = PathBuf::from(std::env::var_os(COMMAND_DIRECTORY_ENV)?);
    let argument_zero = std::env::args_os().next()?;
    let application = Path::new(&argument_zero).file_name()?.to_str()?.to_owned();
    if !valid_application_id(&application) {
        return None;
    }
    let link = directory.join(&application);
    if !fs::symlink_metadata(&link)
        .ok()
        .is_some_and(|metadata| metadata.file_type().is_symlink())
    {
        return None;
    }
    let target = fs::read_link(link).ok()?;
    let executable = std::env::current_exe().ok()?;
    (target == executable).then_some(application)
}

pub fn launch(application: &str) -> Result<(), String> {
    let reply = request(&LauncherRequest::Launch {
        service: LAUNCHER_SERVICE,
        version: LAUNCHER_SERVICE_VERSION,
        application,
    })?;
    match reply {
        LauncherReply::Launched {
            version: LAUNCHER_SERVICE_VERSION,
            application: launched,
        } if launched == application => Ok(()),
        LauncherReply::Unavailable {
            version: LAUNCHER_SERVICE_VERSION,
            reason,
        } => Err(reason),
        LauncherReply::Prepared { version, .. }
        | LauncherReply::Applications { version, .. }
        | LauncherReply::Launched { version, .. }
        | LauncherReply::Unavailable { version, .. } => Err(format!(
            "SeedTerm and the desktop do not agree about application commands (answer version {version})"
        )),
    }
}

/// Retries legacy list on Unavailable for compatibility across desktop rollbacks or app-only
/// updates.
fn startup() -> Result<(Vec<String>, Option<String>), String> {
    match request(&LauncherRequest::Prepare {
        service: LAUNCHER_SERVICE,
        version: LAUNCHER_SERVICE_VERSION,
    })? {
        LauncherReply::Prepared {
            version: LAUNCHER_SERVICE_VERSION,
            mut applications,
            draft,
        } => {
            normalize_applications(&mut applications)?;
            if draft.as_deref().is_some_and(|draft| !valid_draft(draft)) {
                return Err("SeedDesk returned invalid editable startup text".to_owned());
            }
            Ok((applications, draft))
        }
        LauncherReply::Unavailable { .. } => Ok((available_applications()?, None)),
        LauncherReply::Prepared { version, .. }
        | LauncherReply::Applications { version, .. }
        | LauncherReply::Launched { version, .. } => Err(format!(
            "SeedTerm and the desktop do not agree about startup (answer version {version})"
        )),
    }
}

fn available_applications() -> Result<Vec<String>, String> {
    let reply = request(&LauncherRequest::List {
        service: LAUNCHER_SERVICE,
        version: LAUNCHER_SERVICE_VERSION,
    })?;
    let LauncherReply::Applications {
        version: LAUNCHER_SERVICE_VERSION,
        mut applications,
    } = reply
    else {
        return Err("SeedDesk did not return its available application commands".to_owned());
    };
    normalize_applications(&mut applications)?;
    Ok(applications)
}

fn valid_draft(draft: &str) -> bool {
    !draft.is_empty()
        && draft.len() <= MAX_STARTUP_DRAFT_BYTES
        && !draft.chars().any(char::is_control)
}

fn normalize_applications(applications: &mut [String]) -> Result<(), String> {
    if applications.len() > MAX_APPLICATIONS
        || applications
            .iter()
            .any(|application| !valid_application_id(application))
    {
        return Err("SeedDesk returned an invalid application command list".to_owned());
    }
    applications.sort_unstable();
    if applications.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err("SeedDesk returned a repeated application command".to_owned());
    }
    Ok(())
}

fn valid_application_id(identifier: &str) -> bool {
    !identifier.is_empty()
        && identifier.len() <= MAX_APPLICATION_ID_BYTES
        && identifier.split('-').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

/// Packet boundary and bounds belong to the shared app crate; SeedTerm owns only the request, reply
/// parsing, and missing-answer error.
fn request(request: &LauncherRequest<'_>) -> Result<LauncherReply, String> {
    request_through(request, desktop_service::call_for_answer)
}

fn request_through(
    request: &LauncherRequest<'_>,
    call: impl FnOnce(&[u8]) -> Result<Vec<u8>, NoAnswer>,
) -> Result<LauncherReply, String> {
    let body = serde_json::to_vec(request)
        .map_err(|error| format!("SeedTerm could not prepare an application request: {error}"))?;
    let answer = call(&body).map_err(|error| match error {
        NoAnswer::Unreachable(reason) => format!("SeedTerm could not reach the desktop: {reason}"),
        NoAnswer::StillWorking(reason) => format!("The desktop did not answer SeedTerm: {reason}"),
    })?;
    serde_json::from_slice(&answer)
        .map_err(|error| format!("SeedTerm received an invalid desktop answer: {error}"))
}

#[cfg(test)]
#[path = "app_launcher_tests.rs"]
mod tests;

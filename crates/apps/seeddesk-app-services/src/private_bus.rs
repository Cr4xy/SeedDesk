//! Apps launch with no session bus; exec'ing the sibling session-bus-holder preserves the
//! broker-tracked PID, launch namespace, private X server, and descendant-aware bus lifetime while
//! creating a private bus. On it, org.freedesktop.secrets starts SeedDesk's keyring bridge without
//! exposing the login bus.

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::dbus::{current_uid, SESSION_BUS_ADDRESS};

const SESSION_BUS_HOLDER_ARTIFACT: &str = "session-bus-holder";
// The holder's typed option is repeated here because repository applications
// may not depend on the hot-reloadable desktop package. Keep it beside the
// artifact name that already forms the same small executable boundary.
const DOCUMENT_SERVICES_ARGUMENT: &str = "--document-services";
const SOCKET_DIRECTORY_ARGUMENT_PREFIX: &str = "--socket-directory=";

/// Exec-replaces this process behind the bus holder unless SESSION_BUS_ADDRESS is already set;
/// never returns on success. Errors (e.g., no sibling holder outside SeedDesk) leave the app able
/// to continue without a bus.
pub fn enter(app: &str) -> Result<(), String> {
    if std::env::var_os(SESSION_BUS_ADDRESS).is_some_and(|value| !value.is_empty()) {
        return Ok(());
    }
    let executable = std::env::current_exe()
        .map_err(|error| format!("{app} could not locate its executable: {error}"))?;
    let holder = holder_beside(&executable)
        .ok_or_else(|| format!("{app}'s executable has no application registry directory"))?;
    if !holder.is_file() {
        return Err(format!(
            "{app} found no session bus and no bus holder at {}",
            holder.display()
        ));
    }
    let error = command(
        &holder,
        &executable,
        &session_bus_configuration(),
        std::env::args_os().skip(1),
    )
    .exec();
    Err(format!(
        "{app} could not enter its private session bus through {}: {error}",
        holder.display()
    ))
}

fn holder_beside(executable: &Path) -> Option<PathBuf> {
    executable
        .parent()
        .map(|directory| directory.join(SESSION_BUS_HOLDER_ARTIFACT))
}

fn command(
    holder: &Path,
    executable: &Path,
    configuration: &Path,
    arguments: impl IntoIterator<Item = OsString>,
) -> Command {
    let mut command = Command::new(holder);
    if configuration.is_file() {
        let mut argument = OsString::from("--config-file=");
        argument.push(configuration);
        command.arg(argument).arg(DOCUMENT_SERVICES_ARGUMENT);
        if let Some(parent) = configuration.parent() {
            let mut socket_directory = OsString::from(SOCKET_DIRECTORY_ARGUMENT_PREFIX);
            socket_directory.push(parent.join("bus"));
            command.arg(socket_directory);
        }
    }
    command.arg("--").arg(executable).args(arguments);
    seeddesk_tool_sandbox::descriptor_limit::for_child(&mut command);
    command
}

/// Points to the bus configuration SeedDesk's generation writes under /run/user/<uid>. Uses
/// current_uid() (/proc) instead of a libc syscall so apps need no unsafe code.
fn session_bus_configuration() -> PathBuf {
    let uid = current_uid().unwrap_or(0);
    PathBuf::from("/run/user")
        .join(uid.to_string())
        .join("seeddesk/bus.conf")
}

#[cfg(test)]
mod tests {
    use super::{
        command, holder_beside, session_bus_configuration, DOCUMENT_SERVICES_ARGUMENT,
        SESSION_BUS_HOLDER_ARTIFACT,
    };
    use crate::dbus::current_uid;
    use crate::test_support::Directory;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    fn arguments(command: &std::process::Command) -> Vec<String> {
        command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn the_bus_configuration_belongs_to_the_running_user() {
        let uid = current_uid().expect("the kernel states this process's user");
        assert_eq!(
            session_bus_configuration(),
            PathBuf::from("/run/user")
                .join(uid.to_string())
                .join("seeddesk/bus.conf")
        );
    }

    /// Both strings are the holder's own contract, repeated here because an
    /// app may not depend on the desktop package that defines them.
    #[test]
    fn the_holders_contract_is_stated_exactly() {
        assert_eq!(SESSION_BUS_HOLDER_ARTIFACT, "session-bus-holder");
        assert_eq!(DOCUMENT_SERVICES_ARGUMENT, "--document-services");
        assert_eq!(
            super::SOCKET_DIRECTORY_ARGUMENT_PREFIX,
            "--socket-directory="
        );
        assert_eq!(
            holder_beside(Path::new("/var/lib/seeddesk/apps/fixture-app")),
            Some(PathBuf::from("/var/lib/seeddesk/apps/session-bus-holder"))
        );
    }

    #[test]
    fn the_app_runs_again_behind_the_holder_with_its_own_arguments() {
        let session = Directory::new("private-bus");
        let configuration = session.join("bus.conf");
        let launched = || {
            command(
                Path::new("/registry/session-bus-holder"),
                Path::new("/registry/seedterm"),
                &configuration,
                [
                    OsString::from("--working-directory"),
                    OsString::from("/srv"),
                ],
            )
        };
        assert_eq!(
            arguments(&launched()),
            ["--", "/registry/seedterm", "--working-directory", "/srv"],
            "a session that wrote no configuration gets the holder's own bus"
        );
        session.write("bus.conf", "<busconfig/>");
        let configured = format!("--config-file={}", configuration.display());
        let sockets = format!("--socket-directory={}", session.join("bus").display());
        assert_eq!(
            arguments(&launched()),
            [
                configured.as_str(),
                "--document-services",
                sockets.as_str(),
                "--",
                "/registry/seedterm",
                "--working-directory",
                "/srv"
            ]
        );
        assert_eq!(
            launched().get_program(),
            Path::new("/registry/session-bus-holder")
        );
    }
}

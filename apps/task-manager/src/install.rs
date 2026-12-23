//! Installing the history service on another machine.
//!
//! Watching a machine with nothing installed shows it only from the moment a
//! window starts showing it. The history service is the headless recorder this
//! window carries ([`crate::remote::RECORDER`]), running there as a systemd
//! user service, so the machine keeps its own nearly three hours of history
//! whether or not anything is watching.
//!
//! The person installs it, in their own terminal: **Keep history** opens
//! SeedTerm with one line typed in and not run, which runs [`INSTALL`] for that
//! machine. The script sends the recorder and [`SETUP`] there through the
//! person's own `ssh`, which reaches every name this window can watch, then
//! runs the setup through `ssh -t`, so a password or a `sudo` prompt (keeping
//! user services running after logout can need one) is answered where the
//! person can see what asks. Both scripts are plain,
//! commented shell beside the recorder in this app's state directory, where
//! the person can read them before pressing Enter.
//!
//! A running service older than the recorder this window carries is updated
//! without asking: the same script, in batch mode, replaces only the person's
//! own files there. The service stays as the person left it: started again
//! only when it was running, enabled only when it was, and a masked one is
//! not touched at all. Nothing in an update needs a password.

use std::fs::Permissions;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use seeddesk_app_storage::homes::Home;

use crate::remote::{RECORDER, RECORDER_VERSION};

pub const SERVICE: &str = "seeddesk-task-manager-recorder.service";
pub const REMOTE_DIRECTORY: &str = ".local/share/seeddesk-task-manager";

/// The longest line SeedTerm types in for the person.
const MAX_DRAFT_BYTES: usize = 1024;

const INSTALL: &str = r#"#!/bin/sh
# Task Manager's history service, installed on the machine this names:
#   sh install.sh MACHINE
# MACHINE is the SSH name Task Manager watches it by. This copies the
# headless recorder beside this script and setup-VERSION.sh to the machine,
# into ~/.local/share/seeddesk-task-manager there, then runs the setup there.
# Nothing outside your own account is changed, except that keeping user
# services running after you log out may ask for sudo (loginctl enable-linger).
#
#   sh install.sh MACHINE --update
# replaces an older recorder there without asking anything, and is what Task
# Manager runs by itself. It leaves the service running or stopped, enabled
# or disabled, as it was, and changes nothing while the service is masked.
set -eu
machine=$1
mode=${2:-}
here=$(dirname "$0")
version=@VERSION@
# The files are sent into a folder of this run's own there, then renamed
# into place. The recorder there may be this very version, running, and a
# running program's file cannot be written over, only replaced. The setup
# removes such a folder that an interrupted run left behind.
upload=@REMOTE@/upload-$$
place="mv -f -- $upload/task-manager-recorder-$version $upload/setup-$version.sh @REMOTE@/ && rmdir -- $upload"
if [ "$mode" = --update ]; then
    batch='-o BatchMode=yes'
else
    batch=
    echo "Installing Task Manager's history service on $machine..."
fi
# Your login shell there may not be a POSIX one, so sh runs every command.
# The files go through ssh itself: scp reads a name with a colon in it, such
# as an IPv6 address or ssh://HOST:PORT, differently.
# shellcheck disable=SC2086
tar -C "$here" -cf - "task-manager-recorder-$version" "setup-$version.sh" |
    ssh $batch -o ConnectTimeout=15 -- "$machine" "sh -c 'mkdir -p $upload && tar -C $upload -xf -'"
if [ "$mode" = --update ]; then
    ssh -o BatchMode=yes -o ConnectTimeout=15 -- "$machine" "sh -c '$place && sh @REMOTE@/setup-$version.sh --update'"
else
    ssh -t -o ConnectTimeout=15 -- "$machine" "sh -c '$place && sh @REMOTE@/setup-$version.sh'"
fi
"#;

const SETUP: &str = r#"#!/bin/sh
# Task Manager's history service: the setup that runs on the machine itself.
# Run by install.sh on the computer that watches it. It makes
# ~/.local/share/seeddesk-task-manager/task-manager-recorder the recorder this
# copy came with, starts it as the user service @SERVICE@,
# and, unless --update, asks systemd to keep your user services running after
# you log out, which is what keeps the history while nobody is logged in.
set -eu
# This copy goes again however the setup ends.
trap 'rm -f -- "$0"' EXIT
version=@VERSION@
directory="$HOME/@REMOTE@"
if [ "${1:-}" = --update ]; then
    # An update keeps the service as you left it: what systemd says of it now
    # decides what is enabled and started again below.
    enabled=$(systemctl --user is-enabled @SERVICE@ 2>/dev/null) || true
    active=$(systemctl --user is-active @SERVICE@ 2>/dev/null) || true
    case "$enabled" in
        masked*)
            # You masked it: nothing is replaced.
            if [ "$(readlink "$directory/task-manager-recorder" 2>/dev/null)" != "task-manager-recorder-$version" ]; then
                rm -f -- "$directory/task-manager-recorder-$version"
            fi
            exit 0
            ;;
    esac
fi
chmod 0755 "$directory/task-manager-recorder-$version"
# The recorder answers an argument it does not take with status 2. Any other
# answer means this machine cannot run it at all: its C library is older than
# the one it was built against, or it is not an x86_64 Linux machine.
status=0
"$directory/task-manager-recorder-$version" --check >/dev/null 2>&1 || status=$?
if [ "$status" -ne 2 ]; then
    rm -f -- "$directory/task-manager-recorder-$version"
    echo "Task Manager's history service cannot run on $(hostname): its system is too old or not x86_64 Linux. Nothing was installed." >&2
    exit 1
fi
ln -sfn "task-manager-recorder-$version" "$directory/task-manager-recorder"
# Every other version, and the upload folders of installs that never got as
# far as renaming their copies into place.
for old in "$directory"/task-manager-recorder-* "$directory"/setup-*.sh "$directory"/upload-*; do
    case "$old" in
        */task-manager-recorder-"$version" | */setup-"$version".sh) ;;
        *) rm -rf -- "$old" ;;
    esac
done
units="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
mkdir -p "$units"
cat > "$units/@SERVICE@.new" <<'UNIT'
[Unit]
Description=Task Manager history for SeedDesk

[Service]
ExecStart=%h/@REMOTE@/task-manager-recorder
Restart=always
RestartSec=10
Nice=10

[Install]
WantedBy=default.target
UNIT
mv -f "$units/@SERVICE@.new" "$units/@SERVICE@"
systemctl --user daemon-reload
if [ "${1:-}" = --update ]; then
    if [ "$enabled" = enabled ]; then
        systemctl --user enable @SERVICE@ >/dev/null
    fi
    case "$active" in
        active | activating | reloading) systemctl --user restart @SERVICE@ ;;
    esac
else
    systemctl --user enable @SERVICE@ >/dev/null
    systemctl --user restart @SERVICE@
fi
if [ "${1:-}" != --update ]; then
    user=$(id -un)
    if [ "$(loginctl show-user "$user" -p Linger --value 2>/dev/null)" != yes ]; then
        echo "Keeping your user services running after you log out:"
        # The service runs already: without this it only stops at logout.
        loginctl enable-linger "$user" 2>/dev/null ||
            sudo loginctl enable-linger "$user" ||
            echo "Warning: user services will stop when you log out of $(hostname), and no history is kept while they are stopped. To change that, run there: sudo loginctl enable-linger $user" >&2
    fi
    echo "Task Manager's history service runs on $(hostname). Its history starts now."
fi
"#;

fn filled(template: &str) -> String {
    template
        .replace("@VERSION@", RECORDER_VERSION)
        .replace("@REMOTE@", REMOTE_DIRECTORY)
        .replace("@SERVICE@", SERVICE)
}

fn directory() -> Option<PathBuf> {
    Home::State
        .app_directory("seeddesk-task-manager")
        .map(|directory| directory.join("install"))
}

pub fn prepare() -> Result<PathBuf, String> {
    let directory = directory().ok_or_else(|| {
        crate::locale::text("This session has no home folder to keep the installer in.").to_owned()
    })?;
    prepare_in(&directory)
}

fn prepare_in(directory: &Path) -> Result<PathBuf, String> {
    let failed = |_| crate::locale::text("Task Manager could not write its installer.").to_owned();
    std::fs::create_dir_all(directory).map_err(failed)?;
    let recorder = directory.join(format!("task-manager-recorder-{RECORDER_VERSION}"));
    if std::fs::metadata(&recorder)
        .map(|metadata| metadata.len())
        .ok()
        != Some(RECORDER.len() as u64)
    {
        write(&recorder, RECORDER, 0o755).map_err(failed)?;
    }
    write(
        &directory.join(format!("setup-{RECORDER_VERSION}.sh")),
        filled(SETUP).as_bytes(),
        0o644,
    )
    .map_err(failed)?;
    let script = directory.join("install.sh");
    write(&script, filled(INSTALL).as_bytes(), 0o644).map_err(failed)?;
    if let Ok(entries) = std::fs::read_dir(directory) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let current = name == format!("task-manager-recorder-{RECORDER_VERSION}")
                || name == format!("setup-{RECORDER_VERSION}.sh")
                || name == "install.sh";
            if !current {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    Ok(script)
}

fn write(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    let mut file = seeddesk_atomic_file::Replacing::create(path)?;
    file.write_all(bytes)?;
    file.commit_with_permissions(Permissions::from_mode(mode))
}

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

pub fn draft(script: &Path, alias: &str) -> Result<String, String> {
    let line = format!("sh {} {}", quoted(&script.to_string_lossy()), quoted(alias));
    if line.len() > MAX_DRAFT_BYTES || line.chars().any(char::is_control) {
        return Err(crate::locale::text(
            "The installer's place on this computer or the machine's name is too long or contains a control character, so SeedTerm cannot type it in.",
        )
        .to_owned());
    }
    Ok(line)
}

#[must_use]
pub fn update(script: &Path, alias: &str) -> Command {
    let mut command = Command::new("sh");
    command.arg(script).arg(alias).arg("--update");
    command
}

pub fn open_seedterm(draft: &str) -> Result<(), String> {
    let body = serde_json::to_vec(&serde_json::json!({
        "service": "terminal_draft",
        "version": 1,
        "draft": draft,
    }))
    .map_err(|error| error.to_string())?;
    let answer = seeddesk_app_services::desktop_service::call(&body)?;
    let answer: serde_json::Value = serde_json::from_slice(&answer).map_err(|_| {
        crate::locale::text("SeedDesk's answer about SeedTerm could not be read.").to_owned()
    })?;
    match answer.get("result").and_then(serde_json::Value::as_str) {
        Some("opened") => Ok(()),
        _ => Err(answer
            .get("reason")
            .and_then(serde_json::Value::as_str)
            .map_or_else(
                || crate::locale::text("SeedDesk did not open SeedTerm.").to_owned(),
                str::to_owned,
            )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_app_storage::test_support::Directory;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn the_installer_is_written_readable_and_typed_as_one_quoted_line() {
        let scratch = Directory::new("task-manager-installer");
        std::fs::create_dir_all(scratch.path.join("install")).unwrap();
        seeddesk_atomic_file::write(scratch.path.join("install/setup-0000.sh"), "old").unwrap();
        let script = prepare_in(&scratch.path.join("install")).expect("written");
        let install = std::fs::read_to_string(&script).unwrap();
        assert!(install.contains(&format!("version={RECORDER_VERSION}")));
        assert!(install.contains("ssh -t -o ConnectTimeout=15"));
        assert!(!install.contains('@'), "every placeholder is filled");
        // Copied into a folder of the run's own, then renamed into place on
        // the machine, never written over the files there.
        assert!(install.contains("upload=.local/share/seeddesk-task-manager/upload-$$"));
        assert!(
            !install.contains("scp -"),
            "every name ssh takes is reached"
        );
        assert!(install.contains(
            "mv -f -- $upload/task-manager-recorder-$version $upload/setup-$version.sh .local/share/seeddesk-task-manager/"
        ));
        assert!(install.contains(
            r#""sh -c '$place && sh .local/share/seeddesk-task-manager/setup-$version.sh --update'""#
        ));
        assert!(install.contains(
            r#""sh -c '$place && sh .local/share/seeddesk-task-manager/setup-$version.sh'""#
        ));
        let setup = std::fs::read_to_string(
            scratch
                .path
                .join(format!("install/setup-{RECORDER_VERSION}.sh")),
        )
        .unwrap();
        assert!(setup.contains("systemctl --user restart seeddesk-task-manager-recorder.service"));
        assert!(setup.contains(r#""$directory"/setup-*.sh "$directory"/upload-*; do"#));
        assert!(
            setup.contains("ExecStart=%h/.local/share/seeddesk-task-manager/task-manager-recorder")
        );
        let recorder = scratch
            .path
            .join(format!("install/task-manager-recorder-{RECORDER_VERSION}"));
        assert_eq!(std::fs::read(&recorder).unwrap(), RECORDER);
        assert_eq!(std::fs::metadata(&recorder).unwrap().mode() & 0o777, 0o755);
        assert!(!scratch.path.join("install/setup-0000.sh").exists());

        let line = draft(&script, "me's box").expect("short enough");
        assert!(line.starts_with("sh '"));
        assert!(line.ends_with(r"'me'\''s box'"));
        assert!(draft(Path::new(&"x".repeat(1100)), "box").is_err());
        let update = update(&script, "box");
        assert_eq!(
            update
                .get_args()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect::<Vec<_>>()[1..],
            ["box", "--update"]
        );
    }

    fn stand_in(directory: &Path, name: &str, script: &str) {
        write(
            &directory.join(name),
            format!("#!/bin/sh\n{script}").as_bytes(),
            0o755,
        )
        .unwrap();
    }

    fn install_on(
        script: &Path,
        commands: &Path,
        machine: &Path,
        mode: Option<&str>,
        state: (&str, &str),
    ) {
        install_as("box", script, commands, machine, mode, state);
    }

    fn install_as(
        name: &str,
        script: &Path,
        commands: &Path,
        machine: &Path,
        mode: Option<&str>,
        (enabled, active): (&str, &str),
    ) {
        let path = format!(
            "{}:{}",
            commands.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let status = std::process::Command::new("sh")
            .arg(script)
            .arg(name)
            .args(mode)
            .env("PATH", path)
            .env("MACHINE_NAME", name)
            .env("MACHINE_HOME", machine)
            .env("SERVICE_ENABLED", enabled)
            .env("SERVICE_ACTIVE", active)
            .env_remove("XDG_CONFIG_HOME")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .status()
            .expect("sh runs");
        assert!(status.success(), "the installer succeeds in {mode:?}");
    }

    fn machine_in(scratch: &Directory) -> (PathBuf, PathBuf, PathBuf) {
        let script = prepare_in(&scratch.path.join("install")).expect("written");
        // The recorder stands in as a program that answers --check as the
        // real one does, so the setup takes this machine for one it can run.
        let recorder = format!("task-manager-recorder-{RECORDER_VERSION}");
        stand_in(&scratch.path.join("install"), &recorder, "exit 2\n");
        let commands = scratch.path.join("commands");
        std::fs::create_dir_all(&commands).unwrap();
        stand_in(
            &commands,
            "ssh",
            r#"while [ "$1" != -- ]; do shift; done
[ "$2" = "$MACHINE_NAME" ] || exit 255
# What a login shell that is not POSIX is given: one sh and its command.
case "$3" in "sh -c '"*"'") ;; *) exit 254 ;; esac
cd "$MACHINE_HOME" && HOME=$MACHINE_HOME exec sh -c "$3"
"#,
        );
        stand_in(&commands, "scp", "exit 1\n");
        stand_in(&commands, "sudo", "exit 1\n");
        stand_in(
            &commands,
            "systemctl",
            r#"echo "$*" >> "$MACHINE_HOME/systemctl.log" # atomic-write: exempt read only after the installer ended
case "$2" in
    is-enabled) echo "$SERVICE_ENABLED"; [ "$SERVICE_ENABLED" = enabled ] ;;
    is-active) echo "$SERVICE_ACTIVE"; [ "$SERVICE_ACTIVE" = active ] ;;
esac
"#,
        );
        stand_in(&commands, "loginctl", "echo yes\n");
        stand_in(&commands, "hostname", "echo box\n");
        stand_in(&commands, "id", "echo me\n");

        let machine = scratch.path.join("machine");
        std::fs::create_dir_all(&machine).unwrap();
        (script, commands, machine)
    }

    fn systemctl_asked(machine: &Path) -> Vec<String> {
        let log = machine.join("systemctl.log");
        let asked = std::fs::read_to_string(&log).unwrap_or_default();
        let _ = std::fs::remove_file(&log);
        asked
            .lines()
            .map(|line| line.replace(&format!(" {SERVICE}"), ""))
            .collect()
    }

    #[test]
    fn installing_the_version_that_runs_replaces_its_files_instead_of_writing_into_them() {
        let scratch = Directory::new("task-manager-install-run");
        let (script, commands, machine) = machine_in(&scratch);
        let recorder = format!("task-manager-recorder-{RECORDER_VERSION}");
        let carried = std::fs::read(scratch.path.join("install").join(&recorder)).unwrap();
        let directory = machine.join(REMOTE_DIRECTORY);
        install_on(
            &script,
            &commands,
            &machine,
            None,
            ("not-found", "inactive"),
        );
        let installed = directory.join(&recorder);
        assert_eq!(std::fs::read(&installed).unwrap(), carried);
        assert_eq!(
            std::fs::read_link(directory.join("task-manager-recorder")).unwrap(),
            Path::new(&recorder)
        );
        assert!(machine.join(".config/systemd/user").join(SERVICE).exists());

        // The service runs that file now: it may be replaced, never written
        // into. A second name for the running file keeps what it holds.
        let running = directory.join("running");
        std::fs::hard_link(&installed, &running).unwrap();
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt the running file's own bytes, shared by both of its names
        std::fs::write(&running, "the running program").unwrap();
        std::fs::create_dir_all(directory.join("upload-1/nested")).unwrap();
        seeddesk_atomic_file::write(directory.join("upload-1").join(&recorder), "partial").unwrap();
        seeddesk_atomic_file::write(directory.join("task-manager-recorder-0000"), "old").unwrap();
        seeddesk_atomic_file::write(directory.join("setup-0000.sh"), "old").unwrap();

        install_on(
            &script,
            &commands,
            &machine,
            Some("--update"),
            ("enabled", "active"),
        );
        assert_eq!(std::fs::read(&installed).unwrap(), carried);
        assert_eq!(
            std::fs::read(&running).unwrap(),
            b"the running program",
            "the running file was never written into"
        );
        assert_ne!(
            std::fs::metadata(&installed).unwrap().ino(),
            std::fs::metadata(&running).unwrap().ino()
        );
        std::fs::remove_file(&running).unwrap();
        let mut left = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        left.sort();
        assert_eq!(
            left,
            ["task-manager-recorder", recorder.as_str()],
            "nothing else is left there: no older version, no upload folder, no setup"
        );
    }

    #[test]
    fn an_update_leaves_the_service_running_or_stopped_and_enabled_or_disabled_as_it_was() {
        let scratch = Directory::new("task-manager-update-state");
        let (script, commands, machine) = machine_in(&scratch);
        install_on(
            &script,
            &commands,
            &machine,
            None,
            ("not-found", "inactive"),
        );
        assert_eq!(
            systemctl_asked(&machine),
            ["--user daemon-reload", "--user enable", "--user restart"],
            "installing at the person's press enables and starts it"
        );
        let asked_before = [
            "--user is-enabled".to_owned(),
            "--user is-active".to_owned(),
            "--user daemon-reload".to_owned(),
        ];
        for (state, then) in [
            (
                ("enabled", "active"),
                &["--user enable", "--user restart"][..],
            ),
            (("enabled", "inactive"), &["--user enable"][..]),
            (("enabled", "failed"), &["--user enable"][..]),
            (("disabled", "active"), &["--user restart"][..]),
            (("disabled", "inactive"), &[][..]),
        ] {
            install_on(&script, &commands, &machine, Some("--update"), state);
            let expected: Vec<String> = asked_before
                .iter()
                .cloned()
                .chain(then.iter().map(|asked| (*asked).to_owned()))
                .collect();
            assert_eq!(systemctl_asked(&machine), expected, "{state:?}");
        }
    }

    #[test]
    fn every_name_ssh_takes_is_installed_on() {
        let scratch = Directory::new("task-manager-install-names");
        let (script, commands, machine) = machine_in(&scratch);
        let installed = machine
            .join(REMOTE_DIRECTORY)
            .join(format!("task-manager-recorder-{RECORDER_VERSION}"));
        for name in ["me@box", "ssh://me@box:2222", "fe80::1", "box:2222"] {
            install_as(
                name,
                &script,
                &commands,
                &machine,
                None,
                ("not-found", "inactive"),
            );
            assert!(installed.exists(), "{name}");
            std::fs::remove_dir_all(machine.join(REMOTE_DIRECTORY)).unwrap();
        }
    }

    #[test]
    fn services_that_stop_at_logout_are_a_warning_and_not_a_failed_install() {
        let scratch = Directory::new("task-manager-install-linger");
        let (script, commands, machine) = machine_in(&scratch);
        stand_in(
            &commands,
            "loginctl",
            "[ \"$1\" = show-user ] && echo no && exit 0\nexit 1\n",
        );
        install_on(
            &script,
            &commands,
            &machine,
            None,
            ("not-found", "inactive"),
        );
        assert_eq!(
            systemctl_asked(&machine),
            ["--user daemon-reload", "--user enable", "--user restart"]
        );
        let setup = machine
            .join(REMOTE_DIRECTORY)
            .join(format!("setup-{RECORDER_VERSION}.sh"));
        assert!(!setup.exists(), "the setup removes itself");
    }

    #[test]
    fn an_update_changes_nothing_while_the_service_is_masked() {
        let scratch = Directory::new("task-manager-update-masked");
        let (script, commands, machine) = machine_in(&scratch);
        install_on(
            &script,
            &commands,
            &machine,
            None,
            ("not-found", "inactive"),
        );
        systemctl_asked(&machine);
        // What systemctl --user mask leaves.
        let unit = machine.join(".config/systemd/user").join(SERVICE);
        std::fs::remove_file(&unit).unwrap();
        std::os::unix::fs::symlink("/dev/null", &unit).unwrap();
        let directory = machine.join(REMOTE_DIRECTORY);
        let link = std::fs::read_link(directory.join("task-manager-recorder")).unwrap();

        install_on(
            &script,
            &commands,
            &machine,
            Some("--update"),
            ("masked", "active"),
        );
        assert_eq!(
            systemctl_asked(&machine),
            ["--user is-enabled", "--user is-active"],
            "nothing is reloaded, enabled or started"
        );
        assert_eq!(std::fs::read_link(&unit).unwrap(), Path::new("/dev/null"));
        assert_eq!(
            std::fs::read_link(directory.join("task-manager-recorder")).unwrap(),
            link
        );
        assert!(
            !directory
                .join(format!("setup-{RECORDER_VERSION}.sh"))
                .exists(),
            "the setup removes itself"
        );
    }

    #[test]
    fn the_carried_recorder_is_a_linux_program() {
        assert!(RECORDER.starts_with(b"\x7fELF"));
        assert_eq!(RECORDER_VERSION.len(), 16);
    }
}

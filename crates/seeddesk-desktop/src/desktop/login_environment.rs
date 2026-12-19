//! Read the login manager's environment once when declaring the desktop's
//! programs. Each launch can use its reachable SSH agent. Only a new profile
//! uses its time locale, before publishing any personal preferences.
use super::*;
use seeddesk_core::login_session::agent::LoginEnvironment;

#[cfg(not(test))]
const LOGIN_ANSWER: std::time::Duration = std::time::Duration::from_millis(500);

/// The most bytes an agent's socket path may hold, well above any real one.
const MAX_AGENT_PATH_BYTES: usize = 256;

pub(super) fn ssh_agent_environment() -> Option<(String, ApplicationValue)> {
    let path = login_environment().ssh_agent.as_ref()?;
    Some((
        "SSH_AUTH_SOCK".to_owned(),
        ApplicationValue::Literal {
            text: path.to_str()?.to_owned(),
        },
    ))
}

pub(super) fn login_environment() -> &'static LoginEnvironment {
    static LOGIN: OnceLock<LoginEnvironment> = OnceLock::new();
    LOGIN.get_or_init(|| resolve_login_environment().unwrap_or_default())
}

#[cfg(test)]
fn resolve_login_environment() -> Option<LoginEnvironment> {
    None
}

#[cfg(not(test))]
fn resolve_login_environment() -> Option<LoginEnvironment> {
    use std::os::unix::fs::FileTypeExt;
    // SAFETY: getuid always succeeds and reads nothing outside the caller.
    let uid = unsafe { libc::getuid() };
    let mut login = read_login_environment(uid)?;
    login.ssh_agent = login.ssh_agent.filter(|path| {
        reachable_agent(path, uid).is_some()
            && std::fs::metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket())
    });
    Some(login)
}

#[cfg(not(test))]
fn read_login_environment(uid: u32) -> Option<LoginEnvironment> {
    #[cfg(feature = "fault-injection")]
    if let Some(path) = std::env::var_os("SEEDDESK_TEST_LOGIN_ENVIRONMENT") {
        let assignments = std::fs::read_to_string(path).ok()?;
        return Some(LoginEnvironment::from_assignments(assignments.lines()));
    }
    let (answer, answered) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("login-environment".to_owned())
        .spawn(move || {
            let _ = answer.send(crate::login_agent::login_environment(uid));
        })
        .ok()?;
    answered.recv_timeout(LOGIN_ANSWER).ok()?.ok()
}

/// Launches share /run/user/<uid> but have a private /tmp, so agents elsewhere are unreachable.
fn reachable_agent(path: &Path, uid: u32) -> Option<&str> {
    let runtime = PathBuf::from(format!("/run/user/{uid}"));
    let text = path.to_str()?;
    let inside = path.strip_prefix(&runtime).ok()?;
    (text.len() <= MAX_AGENT_PATH_BYTES
        && !text.contains(['\n', '\0'])
        && inside.components().next().is_some()
        && inside
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_))))
    .then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_agent_in_the_login_runtime_directory_is_handed_on() {
        for (path, expected) in [
            ("/run/user/1000/gcr/ssh", true),
            ("/run/user/1000/keyring/ssh", true),
            ("/run/user/1000/openssh_agent", true),
            ("/tmp/ssh-XXXXabcd/agent.1234", false),
            ("/run/user/1001/gcr/ssh", false),
            ("/run/user/1000", false),
            ("/run/user/1000/../1001/gcr/ssh", false),
            ("/run/user/10000/gcr/ssh", false),
            ("relative/agent", false),
        ] {
            assert_eq!(
                reachable_agent(Path::new(path), 1000).is_some(),
                expected,
                "{path}"
            );
        }
        let long = format!("/run/user/1000/{}", "a".repeat(MAX_AGENT_PATH_BYTES));
        assert_eq!(reachable_agent(Path::new(&long), 1000), None);
    }

    #[test]
    fn a_session_without_an_agent_declares_no_agent() {
        assert_eq!(ssh_agent_environment(), None);
        assert!(!program_environment([]).contains_key("SSH_AUTH_SOCK"));
    }
}

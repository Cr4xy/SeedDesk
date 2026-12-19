use std::path::{Path, PathBuf};

pub(crate) fn valid_session_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

pub(crate) fn recorded_login_session_scope(recorded: &str) -> Option<PathBuf> {
    let scope = Path::new(recorded.trim());
    let below = scope.strip_prefix("/sys/fs/cgroup").ok()?;
    if below.components().count() == 0
        || scope
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return None;
    }
    let identity = scope
        .file_name()?
        .to_str()?
        .strip_prefix("session-")?
        .strip_suffix(".scope")?;
    (!identity.is_empty() && identity.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        .then(|| scope.to_path_buf())
}

//! Whether the Merge Manager pushes the work it lands to each repository's
//! `origin`.
//!
//! Pushing is the person's opt-in under Settings → General in the Mutator,
//! which writes [`PUSH_LANDED_WORK_SETTING`] into the repository's Mutator
//! settings file. It covers SeedDesk's canonical branch and every configured
//! asset repository. SeedDesk's own branch is never pushed to the official
//! SeedDesk repository, whatever the setting says: somebody who cloned it
//! would otherwise meet a refused push at every landing, and nobody's local
//! work belongs there unreviewed.

use std::path::Path;

pub const PUSH_LANDED_WORK_SETTING: &str = "push_landed_work_to_origin";

/// A file without the field, and a repository without a settings file, push
/// nothing: publishing landed work is something the person turns on.
pub const PUSH_LANDED_WORK_BY_DEFAULT: bool = false;

/// Reads `push_landed_work_to_origin` fresh from Mutator settings at decision time so any window's
/// change applies immediately; unreadable or untrusted files fail closed (`false`).
#[must_use]
pub fn pushes_landed_work(shared_state_directory: &Path) -> bool {
    #[derive(serde::Deserialize)]
    struct PushSetting {
        schema: u32,
        #[serde(default)]
        push_landed_work_to_origin: bool,
    }
    match seeddesk_core::vm_slots::read_mutator_settings::<PushSetting>(shared_state_directory) {
        Ok(Some((_, setting)))
            if setting.schema == seeddesk_core::vm_slots::MUTATOR_SETTINGS_SCHEMA =>
        {
            setting.push_landed_work_to_origin
        }
        Ok(None) => PUSH_LANDED_WORK_BY_DEFAULT,
        Ok(Some(_)) | Err(_) => false,
    }
}

/// Checks if `url` points to `SeedDesk/SeedDesk` on GitHub (`github.com`, `ssh.github.com`, or
/// `www.github.com`) across HTTPS, scheme SSH, or `git@host:path` forms, ignoring `.git`, trailing
/// slashes, port, user, and case.
#[must_use]
pub fn is_official_seeddesk_repository(url: &str) -> bool {
    let url = url.trim().to_ascii_lowercase();
    let (authority, path) = match url.split_once("://") {
        Some((scheme, rest)) => {
            if !matches!(
                scheme,
                "https" | "http" | "ssh" | "git" | "git+ssh" | "ssh+git"
            ) {
                return false;
            }
            match rest.split_once('/') {
                Some(parts) => parts,
                None => return false,
            }
        }
        // Git's short form, `[user@]host:path`, never has a slash before
        // the colon.
        None => match url.split_once(':') {
            Some((authority, path)) if !authority.contains('/') => (authority, path),
            _ => return false,
        },
    };
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host.split_once(':').map_or(host, |(host, _)| host);
    if !matches!(host, "github.com" | "ssh.github.com" | "www.github.com") {
        return false;
    }
    let path = path.trim_matches('/');
    let path = path
        .strip_suffix(".git")
        .unwrap_or(path)
        .trim_end_matches('/');
    path == "seeddesk/seeddesk"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_address_form_of_the_official_repository_is_recognised() {
        for url in [
            "https://github.com/SeedDesk/SeedDesk",
            "https://github.com/SeedDesk/SeedDesk.git",
            "https://github.com/SeedDesk/SeedDesk/",
            "https://github.com/SeedDesk/SeedDesk.git/",
            "HTTPS://GitHub.com/seeddesk/SEEDDESK.GIT",
            "https://someone@github.com/SeedDesk/SeedDesk",
            "http://github.com/SeedDesk/SeedDesk",
            "ssh://git@github.com/SeedDesk/SeedDesk",
            "ssh://git@github.com/SeedDesk/SeedDesk.git",
            "ssh://git@github.com/SeedDesk/SeedDesk/",
            "ssh://git@github.com:22/SeedDesk/SeedDesk.git",
            "ssh://git@GITHUB.COM/seeddesk/seeddesk.git/",
            "git@github.com:SeedDesk/SeedDesk",
            "git@github.com:SeedDesk/SeedDesk.git",
            "git@github.com:SeedDesk/SeedDesk/",
            "git@github.com:/SeedDesk/SeedDesk.git",
            "git@GitHub.com:seeddesk/seeddesk.GIT/",
            "github.com:SeedDesk/SeedDesk",
            "ssh://git@ssh.github.com:443/SeedDesk/SeedDesk.git",
            "git@ssh.github.com:SeedDesk/SeedDesk.git",
            "https://www.github.com/SeedDesk/SeedDesk",
            "git@WWW.GitHub.com:SeedDesk/SeedDesk.git",
            "  https://github.com/SeedDesk/SeedDesk.git\n",
        ] {
            assert!(is_official_seeddesk_repository(url), "{url}");
        }
    }

    #[test]
    fn forks_and_other_repositories_are_not_the_official_one() {
        for url in [
            "https://github.com/someone/SeedDesk",
            "https://github.com/someone/SeedDesk.git",
            "git@github.com:someone/SeedDesk.git",
            "ssh://git@github.com/someone/SeedDesk",
            "https://github.com/SeedDesk/SeedDeskExtras",
            "https://github.com/SeedDesk/SeedDesk-fork",
            "https://github.com/SeedDesk/SeedDesk/other",
            "https://gitlab.com/SeedDesk/SeedDesk",
            "https://github.com.example.org/SeedDesk/SeedDesk",
            "https://gist.github.com/SeedDesk/SeedDesk",
            "git@ssh.github.com:someone/SeedDesk.git",
            "git@example.org:SeedDesk/SeedDesk.git",
            "/home/someone/SeedDesk.git",
            "file:///home/someone/SeedDesk",
            "../SeedDesk",
            "",
        ] {
            assert!(!is_official_seeddesk_repository(url), "{url}");
        }
    }

    #[test]
    fn landed_work_is_pushed_only_once_the_person_turns_it_on() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory
            .path()
            .join(seeddesk_core::vm_slots::MUTATOR_SETTINGS_FILE_NAME);
        assert!(!pushes_landed_work(directory.path()));
        seeddesk_atomic_file::write(&path, r#"{"schema":1}"#).unwrap();
        assert!(!pushes_landed_work(directory.path()));
        seeddesk_atomic_file::write(&path, r#"{"schema":1,"push_landed_work_to_origin":true}"#)
            .unwrap();
        assert!(pushes_landed_work(directory.path()));
        seeddesk_atomic_file::write(&path, r#"{"schema":2,"push_landed_work_to_origin":true}"#)
            .unwrap();
        assert!(!pushes_landed_work(directory.path()));
        seeddesk_atomic_file::write(&path, b"invalid").unwrap();
        assert!(!pushes_landed_work(directory.path()));
    }
}

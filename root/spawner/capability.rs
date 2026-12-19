//! Display-manager login support is the installed package's: its protected
//! marker beside the one-shot preparer this executable serves. The marker
//! lists, one a line, the login contract versions the package serves, which
//! an account's session program reads before it asks for a login.
use super::{sys, wire};
use std::{fs, io, os::unix::fs::MetadataExt, path::Path};

pub const MARKER: &str = "/usr/lib/seeddesk/spawner/display-manager-adoption-v1";
/// The newest login contract this executable prepares logins with, which
/// every console login gets. Version 1 is the one-shot preparer's operation 23
/// and the supervisor's start with descriptor layout v1. Version 2 adds the
/// login's memory protection (`memory_protection`): the processes standing
/// directly in the login scope move to its `login-leader` group, so an account
/// build must accept the leader anywhere inside its scope; a display manager's
/// session program asks for it with operation 31. A package that changes the
/// contract serves the new version beside every older one an account build
/// that may still be selected speaks.
pub const LOGIN_CONTRACT: u32 = 2;
/// The contract a display manager's operation 23 asks for.
pub const FIRST_LOGIN_CONTRACT: u32 = 1;

/// The versions a marker's text lists, one a line.
fn served(text: &str) -> Option<Vec<u32>> {
    let versions = text
        .strip_suffix('\n')?
        .split('\n')
        .map(|line| line.parse::<u32>().ok().filter(|version| *version > 0))
        .collect::<Option<Vec<_>>>()?;
    (!versions.is_empty() && versions.len() <= 16).then_some(versions)
}

fn protected_directory(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
        return Err(wire::invalid("unsafe fixed capability directory"));
    }
    Ok(())
}
fn marker() -> io::Result<bool> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    for parent in [
        "/usr",
        "/usr/lib",
        "/usr/lib/seeddesk",
        "/usr/lib/seeddesk/spawner",
    ] {
        protected_directory(Path::new(parent))?;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(sys::O_NOFOLLOW | sys::O_CLOEXEC | 0o4000)
        .open(MARKER)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != 0
        || metadata.mode() & 0o022 != 0
        || metadata.nlink() != 1
        || metadata.len() > 64
    {
        return Err(wire::invalid(
            "unsafe installed display-manager capability marker",
        ));
    }
    let mut contents = String::new();
    file.take(65).read_to_string(&mut contents)?;
    Ok(served(&contents).is_some_and(|versions| versions.contains(&LOGIN_CONTRACT)))
}

/// Whether a display manager's login can be prepared: the package installed
/// its marker. Each preparation runs the installed executable afresh, so no
/// running component has to be replaced first.
pub fn ready() -> bool {
    marker().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_package_serves_the_contract_this_executable_prepares_logins_with() {
        let packaged = include_str!("../package/spawner/display-manager-adoption-v1");
        let packaged = served(packaged).unwrap();
        assert!(packaged.contains(&LOGIN_CONTRACT));
        // Account builds that speak only the first contract stay selectable.
        assert!(packaged.contains(&FIRST_LOGIN_CONTRACT));
        assert_eq!(served("1\n2\n"), Some(vec![1, 2]));
        for refused in ["", "1", "0\n", "1\n\n", "x\n"] {
            assert_eq!(served(refused), None, "{refused:?}");
        }
    }
}

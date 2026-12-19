//! Host capabilities shared by launch preflight and the desktop generation.
//! Choose from installed software and protected files, never distribution names.

pub mod camera_policy;

use anyhow::{bail, Context, Result};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    process::Command,
};

pub const POLKIT_AGENT_HELPER: &str = "/usr/lib/polkit-1/polkit-agent-helper-1";
pub const POLKIT_AGENT_SOCKET: &str = "/run/polkit/agent-helper.socket";
const POLKIT_HELPERS: &[&str] = &[
    POLKIT_AGENT_HELPER,
    "/usr/libexec/polkit-1/polkit-agent-helper-1",
];

/// Socket credentials must identify literal root. An unmapped filesystem owner
/// cannot establish the connected peer's identity.
pub fn polkit_socket_peer_is_root(uid: u32) -> bool {
    uid == 0
}

/// Socket activation is preferred; a failed connection may use the separately
/// verified setuid helper, just as polkit's own agent library does.
#[derive(Debug, Default)]
pub struct PolkitTransports {
    pub socket: Option<PathBuf>,
    pub setuid_helper: Option<PathBuf>,
}

impl PolkitTransports {
    pub fn available(&self) -> bool {
        self.socket.is_some() || self.setuid_helper.is_some()
    }
}

pub fn polkit_transports() -> PolkitTransports {
    polkit_transports_at(Path::new("/"), 0)
}

// Alternate roots and owners are solely for filesystem fixtures. Production
// callers always inspect the real host with root as the privileged owner.
fn polkit_transports_at(root: &Path, owner: u32) -> PolkitTransports {
    let socket = root.join(POLKIT_AGENT_SOCKET.trim_start_matches('/'));
    let socket = protected_parents(root, &socket, owner)
        .ok()
        .and_then(|()| fs::symlink_metadata(&socket).ok())
        // A socket must allow clients to write. Its protected parent prevents
        // replacement; the desktop also checks the connected peer's credentials.
        .filter(|metadata| {
            metadata.file_type().is_socket()
                && if owner == 0 {
                    polkit_socket_peer_is_root(metadata.uid())
                } else {
                    metadata.uid() == owner
                }
        })
        .map(|_| socket);
    let setuid_helper = crate::system_executables::first_verified_path(POLKIT_HELPERS, |path| {
        let path = root.join(path.strip_prefix("/").expect("absolute helper path"));
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        protected_parents(root, &path, owner)?;
        if !valid_setuid_helper(metadata.is_file(), metadata.uid(), metadata.mode(), owner) {
            bail!(
                "polkit helper {} is not a protected root-owned setuid executable",
                path.display()
            );
        }
        Ok(Some(path))
    })
    .ok();
    PolkitTransports {
        socket,
        setuid_helper,
    }
}

fn valid_setuid_helper(regular: bool, uid: u32, mode: u32, owner: u32) -> bool {
    regular && owner_matches(uid, owner) && mode & 0o4001 == 0o4001 && mode & 0o022 == 0
}

fn owner_matches(uid: u32, owner: u32) -> bool {
    if owner == 0 {
        crate::system::owner_is_immutable_root(uid)
    } else {
        uid == owner
    }
}

fn protected_parents(root: &Path, path: &Path, owner: u32) -> Result<()> {
    for parent in path.ancestors().skip(1) {
        if !parent.starts_with(root) {
            break;
        }
        let metadata = fs::symlink_metadata(parent)?;
        if !metadata.is_dir()
            || !owner_matches(metadata.uid(), owner)
            || metadata.mode() & 0o022 != 0
        {
            bail!(
                "host software parent {} is not a protected root-owned directory",
                parent.display()
            );
        }
        if parent == root {
            break;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WirePlumberPolicy {
    Legacy,
    Profile,
}

impl WirePlumberPolicy {
    pub fn filename(self) -> &'static str {
        match self {
            Self::Legacy => "policy.conf",
            Self::Profile => "wireplumber.conf",
        }
    }

    pub fn arguments(self) -> &'static [&'static str] {
        match self {
            Self::Legacy => &["--config-file", "policy.conf"],
            Self::Profile => &["--config-file", "wireplumber.conf", "--profile", "policy"],
        }
    }

    /// Use the executable's compiled version, rather than the linked library
    /// version or a stale configuration left by an upgrade.
    pub fn from_version_output(output: &str) -> Result<Self> {
        let version = output
            .lines()
            .find_map(|line| line.trim().strip_prefix("Compiled with libwireplumber "))
            .context("WirePlumber did not report its compiled version")?;
        let release = version.split('-').next().unwrap_or_default();
        let parts = release
            .split('.')
            .map(str::parse::<u32>)
            .collect::<std::result::Result<Vec<_>, _>>()
            .context("WirePlumber reported an invalid version")?;
        let [major, minor, _patch] = parts.as_slice() else {
            bail!("WirePlumber reported an invalid version");
        };
        match (*major, *minor) {
            (0, 4) => Ok(Self::Legacy),
            (0, 5..) | (1.., _) => Ok(Self::Profile),
            _ => bail!("WirePlumber version {version} has no supported private-session policy"),
        }
    }

    /// Verify and retain the bytes used by the private session. The launch
    /// never searches the login user's configuration or unverified XDG paths.
    pub fn verified_configuration(self) -> Result<WirePlumberConfiguration> {
        self.configuration_at(Path::new("/"), 0)
    }

    pub fn verify_configuration(self) -> Result<()> {
        self.verified_configuration().map(|_| ())
    }

    fn configuration_at(self, root: &Path, owner: u32) -> Result<WirePlumberConfiguration> {
        let mut layers = Vec::new();
        for directory in ["etc/wireplumber", "usr/share/wireplumber"] {
            let directory = root.join(directory);
            let mut files = BTreeMap::new();
            read_configuration_tree(root, &directory, &directory, owner, &mut files)?;
            layers.push(files);
        }
        let candidates = ["etc/wireplumber", "usr/share/wireplumber"]
            .map(|directory| root.join(directory).join(self.filename()));
        let names = candidates
            .iter()
            .map(|path| {
                path.to_str()
                    .context("WirePlumber configuration path is not UTF-8")
            })
            .collect::<Result<Vec<_>>>()?;
        let selected = crate::system_executables::first_verified_path(&names, |path| {
            Ok(layers
                .iter()
                .zip(&candidates)
                .find_map(|(files, candidate)| {
                    (path == candidate && files.contains_key(Path::new(self.filename())))
                        .then(|| candidate.clone())
                }))
        })?;
        Ok(WirePlumberConfiguration {
            policy: self,
            selected,
            layers,
        })
    }
}

/// A bounded snapshot of trusted configuration, fragments and Lua scripts.
/// WirePlumber 0.4 sorts merged fragment names globally; 0.5 sorts each layer.
/// Preserve those distinct rules when preparing the explicit search directories.
#[derive(Debug)]
pub struct WirePlumberConfiguration {
    policy: WirePlumberPolicy,
    selected: PathBuf,
    layers: Vec<BTreeMap<PathBuf, Vec<u8>>>,
}

impl WirePlumberConfiguration {
    pub fn selected_path(&self) -> &Path {
        &self.selected
    }

    pub fn configure_command(&self, command: &mut Command, directory: &Path) -> Result<()> {
        fs::create_dir(directory)
            .context("create fresh private WirePlumber configuration directory")?;
        let layers = match self.policy {
            WirePlumberPolicy::Legacy => {
                let mut merged = BTreeMap::new();
                for layer in self.layers.iter().rev() {
                    merged.extend(
                        layer
                            .iter()
                            .map(|(path, bytes)| (path.clone(), bytes.clone())),
                    );
                }
                vec![merged]
            }
            WirePlumberPolicy::Profile => self.layers.clone(),
        };
        let mut directories = Vec::new();
        for (index, files) in layers.iter().enumerate() {
            let layer = directory.join(index.to_string());
            fs::create_dir_all(&layer).context("prepare private WirePlumber configuration")?;
            for (path, bytes) in files {
                let target = layer.join(path);
                fs::create_dir_all(target.parent().context("WirePlumber file has no parent")?)?;
                seeddesk_atomic_file::write(&target, bytes)?;
            }
            directories.push(layer);
        }
        let search =
            std::env::join_paths(&directories).context("form WirePlumber search directories")?;
        // Both releases replace their default search with these variables.
        // 0.4 accepts one directory; 0.5 accepts a colon-separated list.
        command
            .env("WIREPLUMBER_CONFIG_DIR", &search)
            .env("WIREPLUMBER_DATA_DIR", &search)
            .env("XDG_CONFIG_HOME", directory)
            .env("XDG_CONFIG_DIRS", directory)
            .env("XDG_DATA_HOME", directory)
            .env("XDG_DATA_DIRS", directory);
        Ok(())
    }
}

fn read_configuration_tree(
    root: &Path,
    base: &Path,
    path: &Path,
    owner: u32,
    files: &mut BTreeMap<PathBuf, Vec<u8>>,
) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && path == base => return Ok(()),
        Err(error) => return Err(error).context("inspect WirePlumber configuration"),
    };
    protected_parents(root, path, owner)?;
    if !owner_matches(metadata.uid(), owner)
        || metadata.mode() & 0o022 != 0
        || !(metadata.is_dir() || metadata.is_file())
    {
        bail!(
            "WirePlumber configuration {} is not a protected root-owned file or directory",
            path.display()
        );
    }
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            read_configuration_tree(root, base, &entry?.path(), owner, files)?;
        }
    } else {
        let retained_bytes: usize = files.values().map(Vec::len).sum();
        if files.len() >= 4096 || metadata.len() > (16 * 1024 * 1024 - retained_bytes) as u64 {
            bail!("WirePlumber configuration exceeds its inspection bound");
        }
        files.insert(path.strip_prefix(base)?.to_owned(), fs::read(path)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests;

//! The file or folder a sandboxed app is opened on, found by the broker one
//! component at a time, and checked again inside the sandbox before the app
//! runs.
//!
//! A link on the way is followed silently when root alone could have placed
//! it: its folder is owned by root, writable by nobody else, and on the same
//! filesystem as `/` (the system's own `/bin` → `usr/bin`, for example). At any
//! other link the walk reports where the path leads ([`RefusedLink`]), and the
//! desktop shows the person that place and asks before it is opened, so an app
//! is given only what the person saw. The walk holds the object it found
//! ([`OpenPathTarget::object`]), and the sandbox's first program
//! ([`run_app_open_path_check`]) makes sure the object mounted at the opened
//! path is that one before it becomes the app.

use super::*;

pub(super) const OPEN_PATH_CHANGED: &str = "SeedDesk stopped this app before it ran: the file it was opened on changed while it was starting. Open the file again.";

#[derive(Debug)]
pub(in crate::compositor) struct OpenPathTarget {
    /// The path the person opened, where the object appears in the sandbox.
    pub(super) requested: PathBuf,
    /// The same place with every followed link replaced by its target: the
    /// bind's source.
    pub(super) walked: PathBuf,
    /// O_PATH fd pinned for launch lifetime to prevent inode reuse; never passed to child.
    pub(super) object: OwnedFd,
    pub(super) device: u64,
    pub(super) inode: u64,
    /// Whether this account may write the object, decided on the object
    /// itself rather than on a name.
    pub(super) writable: bool,
}

pub(in crate::compositor) use seeddesk_core::link_free::RefusedLink;
use seeddesk_core::{
    desktop_protocol::{valid_kept_open_path_bytes, KeptOpenPath},
    protected_places::{ProtectedPlaces, Standing},
};

/// Why a launch opened on a path waits for the person's answer: the walk went
/// through a link root alone could not have placed, or leads to or holds
/// SeedDesk's own places, or both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::compositor) struct OpenPathQuestion {
    pub(in crate::compositor) link: Option<RefusedLink>,
    pub(in crate::compositor) own_files: Option<Standing>,
    pub(in crate::compositor) target: PathBuf,
    pub(in crate::compositor) write: bool,
}

impl std::fmt::Display for OpenPathQuestion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.link, &self.own_files) {
            (Some(link), Some(_)) => write!(
                f,
                "{} leads to {} (SeedDesk's own places)",
                link.link.display(),
                self.target.display()
            ),
            (Some(link), None) => write!(f, "{link}"),
            (None, Some(_)) => write!(f, "{} touches SeedDesk's own places", self.target.display()),
            (None, None) => write!(f, "{} waits for the person's answer", self.target.display()),
        }
    }
}

impl std::error::Error for OpenPathQuestion {}

fn object_is_writable(object: &OwnedFd) -> bool {
    // descriptor-path: in-process the check runs here and names no child's descriptor
    let Ok(path) = CString::new(format!("/proc/self/fd/{}", object.as_raw_fd())) else {
        return false;
    };
    // SAFETY: `path` is NUL-terminated; `faccessat` only checks permission,
    // following the descriptor's link to the open object, not a name.
    unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::W_OK, libc::AT_EACCESS) == 0 }
}

fn own_files_covered(kept_open_paths: &[KeptOpenPath], walked: &Path, writable: bool) -> bool {
    kept_open_paths.iter().any(|kept| {
        (!writable || kept.write)
            && valid_kept_open_path_bytes(&kept.place)
            && walked.starts_with(Path::new(OsStr::from_bytes(&kept.place)))
    })
}

/// Walks `raw`, the path the person opened, from `/`, and returns the object
/// it leads to. A link root alone could have placed is followed; any other
/// link or any of SeedDesk's own places is opened only when `confirmed` names
/// the place the path leads to, or (for SeedDesk's own places without a link)
/// when `kept_open_paths` covers it; otherwise the walk ends in
/// [`OpenPathQuestion`].
pub(in crate::compositor) fn walk_open_path(
    raw: &[u8],
    session_home: &Path,
    confirmed: Option<&Path>,
    places: &ProtectedPlaces,
    kept_open_paths: &[KeptOpenPath],
) -> Result<OpenPathTarget> {
    walk_open_path_trusting(
        raw,
        session_home,
        confirmed,
        places,
        kept_open_paths,
        |holder, root_device| {
            seeddesk_core::link_free::root_placed(
                holder.st_uid,
                holder.st_mode,
                holder.st_dev,
                root_device,
            )
        },
    )
}

/// [`walk_open_path`], with `placed_by_root` deciding from the status of the
/// folder holding a link, and the device of `/`, whether root alone could
/// have placed that link. The walk itself is the shared one
/// ([`seeddesk_core::link_free::walk_links_trusting`]); this adds the launch's
/// bounds, the places never opened, SeedDesk's own places, and the person's
/// confirmation.
fn walk_open_path_trusting(
    raw: &[u8],
    session_home: &Path,
    confirmed: Option<&Path>,
    places: &ProtectedPlaces,
    kept_open_paths: &[KeptOpenPath],
    placed_by_root: impl Fn(&libc::stat, u64) -> bool,
) -> Result<OpenPathTarget> {
    ensure!(
        !raw.is_empty() && raw.len() <= MAX_LAUNCH_PARAMETER_BYTES && !raw.contains(&0),
        "sandbox open_path target is empty, oversized, or contains NUL"
    );
    let requested = PathBuf::from(OsStr::from_bytes(raw));
    ensure!(
        requested.is_absolute(),
        "sandbox open_path target must be absolute"
    );
    ensure!(
        !requested.components().any(|component| matches!(
            component,
            std::path::Component::ParentDir | std::path::Component::Prefix(_)
        )),
        "sandbox open_path target must not contain parent-directory traversal"
    );
    let walk = seeddesk_core::link_free::walk_links_trusting(&requested, placed_by_root)?;
    ensure!(
        walk.walked.as_os_str().len() <= MAX_LAUNCH_PARAMETER_BYTES,
        "{} leads to a path that is too long to open",
        requested.display()
    );
    for candidate in [&requested, &walk.walked] {
        ensure!(
            !is_forbidden_open_path(candidate, session_home),
            "refusing to expose protected host path {} via open_path",
            candidate.display()
        );
    }
    ensure!(
        walk.is_file() || walk.is_dir(),
        "{} is neither a file nor a folder, so SeedDesk does not open it in a sandboxed app",
        requested.display()
    );
    let writable = object_is_writable(&walk.object);
    let (standing, error) = places.standing(&walk);
    if let Some(error) = error {
        warn!(
            event = "open_path_protected_places_check_failed",
            path = %walk.walked.display(),
            error = %format_args!("{error:#}"),
            "could not read one location record while checking SeedDesk's own places"
        );
    }
    let own_files = match standing {
        Standing::Free => None,
        _ if own_files_covered(kept_open_paths, &walk.walked, writable) => None,
        standing => Some(standing),
    };
    let link = walk.refused_link();
    if (link.is_some() || own_files.is_some()) && confirmed != Some(walk.walked.as_path()) {
        return Err(OpenPathQuestion {
            link,
            own_files,
            target: walk.walked,
            write: writable,
        }
        .into());
    }
    Ok(OpenPathTarget {
        requested,
        walked: walk.walked,
        object: walk.object,
        device: walk.device,
        inode: walk.inode,
        writable,
    })
}

/// Refuses an opened object that is also the source of another bind of the
/// sandbox, so the opened path's bind is the only mount inside whose root is
/// that object.
pub(super) fn refuse_object_bound_elsewhere(
    bound: &[PathBuf],
    target: &OpenPathTarget,
) -> Result<()> {
    for source in bound {
        if let Ok(metadata) = fs::metadata(source) {
            ensure!(
                (metadata.dev(), metadata.ino()) != (target.device, target.inode),
                "{} is already part of the app's sandbox, so SeedDesk does not open it there",
                target.requested.display()
            );
        }
    }
    Ok(())
}

pub(super) fn open_path_check_prefix(
    broker_executable: &Path,
    target: &OpenPathTarget,
) -> Vec<OsString> {
    vec![
        broker_executable.as_os_str().to_owned(),
        OsString::from(APP_OPEN_PATH_CHECK_ARGUMENT),
        OsString::from("--expect"),
        OsString::from(format!("{}:{}", target.device, target.inode)),
        target.requested.as_os_str().to_owned(),
        OsString::from("--"),
    ]
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AppOpenPathCheckArgs {
    pub(crate) device: u64,
    pub(crate) inode: u64,
    pub(crate) path: PathBuf,
    pub(crate) program: OsString,
    pub(crate) args: Vec<OsString>,
}

/// Parses the arguments after `--seeddesk-app-open-path-check`:
/// `--expect <st_dev>:<st_ino> <requested path> -- <program> [arguments…]`.
pub(crate) fn parse_app_open_path_check_args(
    arguments: &[OsString],
) -> Result<AppOpenPathCheckArgs> {
    let [expect, pair, path, separator, program, args @ ..] = arguments else {
        bail!("--seeddesk-app-open-path-check needs --expect <device>:<inode> <path> -- <program>");
    };
    ensure!(
        expect == "--expect",
        "--seeddesk-app-open-path-check expects --expect first, not {expect:?}"
    );
    let (device, inode) = pair
        .to_str()
        .and_then(|pair| pair.split_once(':'))
        .and_then(|(device, inode)| Some((device.parse().ok()?, inode.parse().ok()?)))
        .with_context(|| format!("--expect takes <device>:<inode>, not {pair:?}"))?;
    let path = PathBuf::from(path);
    ensure!(
        path.is_absolute(),
        "--seeddesk-app-open-path-check needs an absolute path, not {}",
        path.display()
    );
    ensure!(
        separator == "--",
        "--seeddesk-app-open-path-check expects '--' after the path"
    );
    ensure!(
        !program.is_empty(),
        "missing program after '--' for --seeddesk-app-open-path-check"
    );
    Ok(AppOpenPathCheckArgs {
        device,
        inode,
        path,
        program: program.clone(),
        args: args.to_vec(),
    })
}

/// Whether `path` itself (never a link's target) is the root of a mount whose
/// object has this device and inode.
pub(crate) fn mounted_object_matches(path: &Path, device: u64, inode: u64) -> Result<bool> {
    let c_path = CString::new(path.as_os_str().as_bytes()).context("the path contains NUL")?;
    // SAFETY: zeroed `statx` is a valid output buffer.
    let mut stat: libc::statx = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is NUL-terminated and `stat` is writable.
    if unsafe {
        libc::statx(
            libc::AT_FDCWD,
            c_path.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
            libc::STATX_BASIC_STATS,
            &mut stat,
        )
    } != 0
    {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("inspect {}", path.display()));
    }
    let mount_root = u64::try_from(libc::STATX_ATTR_MOUNT_ROOT).unwrap_or(0);
    Ok(stat.stx_attributes_mask & mount_root != 0
        && stat.stx_attributes & mount_root != 0
        && libc::makedev(stat.stx_dev_major, stat.stx_dev_minor) == device
        && stat.stx_ino == inode)
}

/// The sandbox's first program, before every launch opened on a file or
/// folder: it becomes the app only when the object mounted at the opened path
/// is the one the broker checked. Returns only when it did not become the app.
pub fn run_app_open_path_check(arguments: &[OsString]) -> i32 {
    let checked = parse_app_open_path_check_args(arguments).and_then(|parsed| {
        mounted_object_matches(&parsed.path, parsed.device, parsed.inode)
            .map(|matches| (parsed, matches))
    });
    match checked {
        Ok((parsed, true)) => {
            let error = Command::new(&parsed.program).args(&parsed.args).exec();
            eprintln!(
                "SeedDesk could not start the app's program {}: {error}",
                Path::new(&parsed.program).display()
            );
            1
        }
        Ok((_, false)) => {
            eprintln!("{OPEN_PATH_CHANGED}");
            1
        }
        Err(error) => {
            eprintln!("{OPEN_PATH_CHANGED}");
            eprintln!("({error:#})");
            1
        }
    }
}

#[cfg(test)]
#[path = "open_path_target_tests.rs"]
mod tests;

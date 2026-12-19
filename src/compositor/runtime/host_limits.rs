use super::*;

/// Observe the package's inotify allowance before launching clients. This
/// remains advisory, as it was when the broker tried to raise the allowance;
/// only the fixed host package writes it, at boot and package installation.
pub(super) fn inspect_host_limits() {
    let path = Path::new("/proc/sys/fs/inotify/max_user_instances");
    let floor = crate::resource_control::inotify_instance_floor();
    match inotify_limit_at(path) {
        Ok(current) if current >= floor => info!(
            event = "host_limit_sufficient",
            limit = "fs.inotify.max_user_instances",
            current,
            floor,
            "the host package left enough directory-watch instances for every program of the desktop user"
        ),
        Ok(current) => warn!(
            event = "host_limit_below_floor",
            limit = "fs.inotify.max_user_instances",
            current,
            floor,
            "the directory-watch allowance is too low; {}",
            crate::resource_control::HOST_KERNEL_SETTINGS_REPAIR
        ),
        Err(error) => warn!(
            event = "host_limit_unreadable",
            limit = "fs.inotify.max_user_instances",
            floor,
            %error,
            "could not check the directory-watch allowance; {}",
            crate::resource_control::HOST_KERNEL_SETTINGS_REPAIR
        ),
    }
}

fn inotify_limit_at(path: &Path) -> Result<u64, String> {
    let mut contents = String::new();
    File::open(path)
        .and_then(|file| file.take(65).read_to_string(&mut contents))
        .map_err(|error| error.to_string())?;
    let value = contents.strip_suffix('\n').unwrap_or(&contents);
    if contents.len() > 64
        || value.is_empty()
        || !value.bytes().all(|byte| byte.is_ascii_digit())
        || (value.len() > 1 && value.starts_with('0'))
    {
        return Err("the kernel limit is not a whole number".to_owned());
    }
    value.parse::<u64>().map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspecting_the_allowance_never_changes_it_or_creates_a_missing_interface() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("limit");
        assert!(inotify_limit_at(&path).is_err());
        assert!(!path.exists());
        for (contents, expected) in [
            ("128\n", Some(128)),
            ("1024\n", Some(1024)),
            ("16384\n", Some(16384)),
            ("", None),
            ("+128\n", None),
            ("128\n256\n", None),
            ("0128\n", None),
        ] {
            seeddesk_atomic_file::write(&path, contents).unwrap();
            assert_eq!(inotify_limit_at(&path).ok(), expected);
            assert_eq!(fs::read_to_string(&path).unwrap(), contents);
        }
    }
}

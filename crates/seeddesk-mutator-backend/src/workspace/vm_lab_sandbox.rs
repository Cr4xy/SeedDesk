//! The sandbox the interactive VM lab's emulator, and the `qemu-img` that
//! creates its private overlay, run in.
//!
//! Both programs need the host's system folders, the lab's work folder, the
//! read-only share the guest installs from and the two image files the plan
//! names; the emulator also needs its own control-socket folder. They are
//! shown exactly that: the host root read-only with the home folder and
//! everything else outside the system folders masked, a private `/tmp` and
//! `/run`, and the lab's places bound back one by one.
//!
//! The VM cache the images come from is a folder build jobs can write, so a
//! name there may be replaced at any moment. Each image is therefore opened
//! here without following a link, bound from that descriptor, and compared
//! inside the sandbox with what was opened, by the tool sandbox's own check
//! ([`seeddesk_tool_sandbox::check_held_places`]): Bubblewrap mounts what a
//! descriptor's path names when it mounts, not necessarily the object it was
//! given. On a difference nothing starts, and the sandbox ends with the status
//! [`seeddesk_tool_sandbox::changed`] recognizes.
//!
//! Every other place is bound by path, and none of them can be written from
//! any sandbox: the work folder and its share lie in the chat's shared state,
//! which chat sandboxes mask and build jobs see only two files of, and the
//! control-socket folder lies under `/run`, which every sandbox masks.

use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, RawFd},
        unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{bail, Context, Result};
use seeddesk_core::spawner::{ChildValue, Slot, SlotRange};
use seeddesk_tool_sandbox::Identity;

use crate::gate::DescriptorBinds;

/// The two images a lab's guest runs from, each opened once and kept open
/// with the identity it had when it was opened.
pub(crate) struct VmLabImages {
    images: [HeldImage; 2],
}

struct HeldImage {
    path: PathBuf,
    file: File,
    identity: Identity,
}

impl VmLabImages {
    /// Open provisioned and base images without following symlinks or blocking on writers, and
    /// require regular files so a symlink or FIFO swapped in after validation is rejected.
    pub(crate) fn open(provisioned: &Path, base: &Path) -> Result<Self> {
        Ok(Self {
            images: [
                HeldImage::open(provisioned, "provisioned")?,
                HeldImage::open(base, "base")?,
            ],
        })
    }

    /// Each image's descriptor, at the slot the sandbox's arguments name it
    /// by.
    pub(crate) fn at_slots(&self) -> Result<Vec<(BorrowedFd<'_>, Slot)>> {
        self.images
            .iter()
            .enumerate()
            .map(|(index, image)| Ok((image.file.as_fd(), image_slot(index)?)))
            .collect()
    }

    pub(crate) fn raw_at_slots(&self) -> Result<Vec<(RawFd, Slot)>> {
        Ok(self
            .at_slots()?
            .into_iter()
            .map(|(descriptor, slot)| (descriptor.as_raw_fd(), slot))
            .collect())
    }

    /// The same images, with the identity kept for one of them taken from
    /// `other` instead: what the check inside the sandbox sees when that
    /// image's name was replaced after it was opened.
    #[cfg(test)]
    pub(crate) fn with_identity_of(mut self, index: usize, other: impl AsFd) -> Self {
        self.images[index].identity = Identity::of_descriptor(other).unwrap();
        self
    }
}

impl HeldImage {
    fn open(path: &Path, which: &str) -> Result<Self> {
        let refusal = || {
            format!(
                "the {which} VM image at {} is not a regular file; `make vm-build` prepares it \
                 on this machine",
                path.display()
            )
        };
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .with_context(refusal)?;
        let metadata = file.metadata().with_context(refusal)?;
        if !metadata.file_type().is_file() {
            bail!(refusal());
        }
        let identity = Identity::of_descriptor(&file).with_context(refusal)?;
        Ok(Self {
            path: path.to_owned(),
            file,
            identity,
        })
    }
}

fn image_slot(index: usize) -> Result<Slot> {
    Ok(SlotRange::BOUND_FILES.slot(index)?)
}

pub(crate) struct VmLabPlaces<'a> {
    /// The lab's work folder, writable.
    pub(crate) work: &'a Path,
    /// The share the guest installs from, inside the work folder, read-only.
    pub(crate) share: &'a Path,
    /// The emulator's own control-socket folder in the account's runtime
    /// folder, writable; none for the overlay's `qemu-img`.
    pub(crate) qmp_folder: Option<&'a Path>,
}

/// The Bubblewrap command that runs `program` in a lab's sandbox, its
/// arguments naming each of `images` at the slot [`VmLabImages::at_slots`]
/// hands it at. Started at normal priority: the lab is interactive.
pub(crate) fn vm_lab_sandbox(
    places: &VmLabPlaces<'_>,
    images: &VmLabImages,
    program: &[impl AsRef<OsStr>],
) -> Result<Command> {
    if program.is_empty() {
        bail!("the VM lab's sandbox was given no program to run");
    }
    let bwrap = Path::new("/usr/bin/bwrap");
    let metadata = fs::metadata(bwrap).context("inspect required /usr/bin/bwrap")?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        bail!("/usr/bin/bwrap is not a regular executable file");
    }
    let mut command = seeddesk_core::sandbox::namespace_command(bwrap);
    command.args([
        "--die-with-parent",
        "--new-session",
        "--unshare-pid",
        "--cap-drop",
        "ALL",
    ]);
    super::allowlist::host_root(&mut command)?;
    command.args([
        "--dev", "/dev", "--tmpfs", "/dev/shm", "--proc", "/proc", "--tmpfs", "/tmp", "--tmpfs",
        "/run",
    ]);
    // systemd-resolved's /etc/resolv.conf targets masked /run, so rebind it for guest DNS.
    let binds = DescriptorBinds::default();
    let resolv_conf = Path::new("/etc/resolv.conf");
    if let Some(resolver) = seeddesk_core::sandbox::resolver_binding(resolv_conf)? {
        command
            .arg("--dir")
            .arg(resolver.parent)
            .arg("--ro-bind")
            .arg(&resolver.source)
            .arg(resolver.destination);
        super::allowlist::read_only_published_alias(
            &mut command,
            &binds,
            resolv_conf,
            &resolver.source,
        )?;
    } else {
        super::allowlist::read_only_input(&mut command, &binds, resolv_conf)?;
    }
    if fs::symlink_metadata("/dev/kvm").is_ok_and(|metadata| {
        !metadata.file_type().is_symlink() && metadata.file_type().is_char_device()
    }) {
        command.args(["--dev-bind", "/dev/kvm", "/dev/kvm"]);
    }
    command.arg("--bind").arg(places.work).arg(places.work);
    // The share lies inside the work folder, so it is bound after it.
    command.arg("--ro-bind").arg(places.share).arg(places.share);
    if let Some(folder) = places.qmp_folder {
        // QEMU creates its socket at the planned path, and the controller
        // connects to that path from outside. The folder lies in the
        // account's runtime folder below the private `/run` made above.
        let parent = folder
            .parent()
            .context("the VM lab's control folder has no parent")?;
        command.arg("--dir").arg(parent);
        command.arg("--bind").arg(folder).arg(folder);
    }
    for (index, image) in images.images.iter().enumerate() {
        command
            .arg("--ro-bind-fd")
            .arg(ChildValue::number(image_slot(index)?).render())
            .arg(&image.path);
    }
    command.arg("--chdir").arg(places.work);
    let held = images
        .images
        .iter()
        .map(|image| (image.path.clone(), image.identity))
        .collect::<Vec<_>>();
    seeddesk_tool_sandbox::check_held_places(&mut command, &held);
    command.args(program);
    Ok(command)
}

/// Test fixture under home (which every lab sandbox masks) with a third cache file, sibling file,
/// work/share dirs, and another lab's control folder; control folder names stay short to fit Unix
/// socket path limits.
#[cfg(test)]
pub(crate) mod test_fixture {
    use super::*;

    pub(crate) const CHAT: &str = "0123456789abcdef0123456789abcdef";

    pub(crate) struct LabFixture {
        _root: tempfile::TempDir,
        pub(crate) cache: PathBuf,
        pub(crate) provisioned: PathBuf,
        pub(crate) base: PathBuf,
        pub(crate) third: PathBuf,
        pub(crate) beside: PathBuf,
        pub(crate) runtime: PathBuf,
        pub(crate) qmp_folder: PathBuf,
        pub(crate) other_lab_file: PathBuf,
        pub(crate) work: PathBuf,
        pub(crate) share: PathBuf,
    }

    impl LabFixture {
        pub(crate) fn new() -> Self {
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap();
            let root = tempfile::Builder::new()
                .prefix(".vm-lab-")
                .tempdir_in(home)
                .unwrap();
            let cache = root.path().join("vm-cache");
            let runtime = root.path().join("run");
            let work = root.path().join("state").join(CHAT);
            let share = work.join("artifact-source");
            let qmp_folder = runtime.join("lab");
            let other_lab = runtime.join("other-lab");
            for folder in [&cache, &share, &qmp_folder, &other_lab] {
                fs::create_dir_all(folder).unwrap();
            }
            fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
            let fixture = Self {
                provisioned: cache.join("provisioned.qcow2"),
                base: cache.join("base.qcow2"),
                third: cache.join("other.qcow2"),
                beside: root.path().join("beside-the-cache"),
                other_lab_file: other_lab.join("qmp.sock"),
                cache,
                runtime,
                qmp_folder,
                work,
                share,
                _root: root,
            };
            for (path, contents) in [
                (&fixture.provisioned, "provisioned image\n"),
                (&fixture.base, "base image\n"),
                (&fixture.third, "another cached image\n"),
                (&fixture.beside, "beside the cache\n"),
                (&fixture.other_lab_file, "another lab's\n"),
                (&fixture.share.join("medium"), "medium\n"),
            ] {
                seeddesk_atomic_file::write(path, contents).unwrap();
            }
            fixture
        }

        pub(crate) fn images(&self) -> VmLabImages {
            VmLabImages::open(&self.provisioned, &self.base).unwrap()
        }

        /// The emulator's places, or with `qmp` false the overlay's.
        pub(crate) fn places(&self, qmp: bool) -> VmLabPlaces<'_> {
            VmLabPlaces {
                work: &self.work,
                share: &self.share,
                qmp_folder: qmp.then_some(self.qmp_folder.as_path()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_fixture::LabFixture;
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn arguments(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|argument| argument.to_str().unwrap().to_owned())
            .collect()
    }

    fn text(path: &Path) -> String {
        path.to_str().unwrap().to_owned()
    }

    fn identity_text(path: &Path) -> String {
        let metadata = fs::metadata(path).unwrap();
        format!("{}:{}", metadata.dev(), metadata.ino())
    }

    fn binds(arguments: &[String], flag: &str) -> Vec<(usize, String, String)> {
        arguments
            .windows(3)
            .enumerate()
            .filter(|(_, triple)| triple[0] == flag)
            .map(|(index, triple)| (index, triple[1].clone(), triple[2].clone()))
            .collect()
    }

    fn position(arguments: &[String], pair: [&str; 2]) -> usize {
        arguments
            .windows(2)
            .position(|window| window[0] == pair[0] && window[1] == pair[1])
            .unwrap_or_else(|| panic!("{pair:?} in {arguments:?}"))
    }

    fn sandbox(fixture: &LabFixture, images: &VmLabImages, qmp: bool, script: &str) -> Command {
        vm_lab_sandbox(
            &fixture.places(qmp),
            images,
            &["/usr/bin/sh", "-c", script, "vm-lab-test"],
        )
        .unwrap()
    }

    fn run(command: Command, images: &VmLabImages) -> std::process::Output {
        let mut sandbox = crate::SandboxCommand::from(command);
        for (descriptor, slot) in images.raw_at_slots().unwrap() {
            sandbox.inherit(descriptor, slot);
        }
        sandbox.supervised_output().unwrap()
    }

    #[test]
    fn the_sandbox_binds_the_labs_places_and_checks_the_images_before_its_program() {
        let fixture = LabFixture::new();
        let images = fixture.images();
        for qmp in [true, false] {
            let command = vm_lab_sandbox(
                &fixture.places(qmp),
                &images,
                &["qemu-system-x86_64", "-name", "guest"],
            )
            .unwrap();
            let arguments = arguments(&command);
            let image_binds = binds(&arguments, "--ro-bind-fd")
                .into_iter()
                .map(|(_, _, destination)| destination)
                .collect::<Vec<_>>();
            assert_eq!(
                image_binds,
                [text(&fixture.provisioned), text(&fixture.base)]
            );
            let writable = binds(&arguments, "--bind");
            let work = text(&fixture.work);
            let qmp_folder = text(&fixture.qmp_folder);
            let expected = if qmp {
                vec![
                    (work.clone(), work.clone()),
                    (qmp_folder.clone(), qmp_folder.clone()),
                ]
            } else {
                vec![(work.clone(), work.clone())]
            };
            assert_eq!(
                writable
                    .iter()
                    .map(|(_, source, destination)| (source.clone(), destination.clone()))
                    .collect::<Vec<_>>(),
                expected
            );
            if qmp {
                let runtime = text(&fixture.runtime);
                let qmp_bind = writable[1].0;
                assert!(position(&arguments, ["--tmpfs", "/run"]) < qmp_bind);
                assert!(position(&arguments, ["--dir", &runtime]) < qmp_bind);
            }
            let share = text(&fixture.share);
            let share_bind = binds(&arguments, "--ro-bind")
                .into_iter()
                .find(|(_, source, destination)| *source == share && *destination == share)
                .expect("the share is bound read-only")
                .0;
            assert!(
                writable[0].0 < share_bind,
                "the share comes after the work folder"
            );
            assert!(arguments.contains(&"--die-with-parent".to_owned()));
            assert!(arguments.contains(&"--unshare-pid".to_owned()));
            assert!(!arguments.contains(&"--unshare-net".to_owned()));
            for hidden in [text(&fixture.cache), text(&fixture.runtime)] {
                for flag in ["--bind", "--ro-bind", "--dev-bind"] {
                    assert!(
                        binds(&arguments, flag)
                            .iter()
                            .all(|(_, source, destination)| {
                                *source != hidden && *destination != hidden
                            }),
                        "{hidden} is bound: {arguments:?}"
                    );
                }
            }

            let checked = position(&arguments, ["--chdir", &work]) + 2;
            let mut expected_check = Command::new("unused");
            seeddesk_tool_sandbox::check_held_places(
                &mut expected_check,
                &[
                    (
                        fixture.provisioned.clone(),
                        Identity::of_descriptor(File::open(&fixture.provisioned).unwrap()).unwrap(),
                    ),
                    (
                        fixture.base.clone(),
                        Identity::of_descriptor(File::open(&fixture.base).unwrap()).unwrap(),
                    ),
                ],
            );
            let mut tail = super::tests::arguments(&expected_check);
            tail.extend(["qemu-system-x86_64", "-name", "guest"].map(str::to_owned));
            assert_eq!(arguments[checked..], tail[..]);
            assert_eq!(arguments[checked..checked + 2], ["/usr/bin/sh", "-c"]);
            assert_eq!(
                arguments[checked + 3..checked + 9],
                [
                    "check".to_owned(),
                    "2".to_owned(),
                    text(&fixture.provisioned),
                    identity_text(&fixture.provisioned),
                    text(&fixture.base),
                    identity_text(&fixture.base),
                ]
            );
        }
    }

    #[test]
    fn a_link_or_a_fifo_at_an_image_is_refused_before_anything_starts() {
        for (index, kind) in [(0, "link"), (1, "link"), (0, "fifo"), (1, "fifo")] {
            let fixture = LabFixture::new();
            let place = [&fixture.provisioned, &fixture.base][index];
            fs::remove_file(place).unwrap();
            if kind == "link" {
                std::os::unix::fs::symlink(&fixture.third, place).unwrap();
            } else {
                let name = std::ffi::CString::new(text(place)).unwrap();
                assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            }
            let refusal = match VmLabImages::open(&fixture.provisioned, &fixture.base) {
                Ok(_) => panic!("a {kind} at image {index} was accepted"),
                Err(error) => format!("{error:#}"),
            };
            let which = ["provisioned", "base"][index];
            assert!(
                refusal.starts_with(&format!(
                    "the {which} VM image at {} is not a regular file; `make vm-build` prepares \
                     it on this machine",
                    place.display()
                )),
                "{refusal}"
            );
        }
    }

    #[test]
    fn the_sandbox_shows_the_lab_its_places_and_nothing_else_of_the_account() {
        let fixture = LabFixture::new();
        let images = fixture.images();
        let script = "try() { name=$1; shift; if \"$@\" >/dev/null 2>&1; then echo \"$name yes\"; \
                      else echo \"$name no\"; fi; }\n\
                      try provisioned cat \"$1\"\n\
                      try base cat \"$2\"\n\
                      try other-cached-image cat \"$3\"\n\
                      try beside-the-cache cat \"$4\"\n\
                      try other-lab cat \"$5\"\n\
                      try write-work sh -c 'echo made > \"$1\"' - \"$6\" # atomic-write: exempt a probe of whether the place is writable\n\
                      try write-share sh -c 'echo made > \"$1\"' - \"$7\" # atomic-write: exempt a probe of whether the place is writable\n\
                      try resolver cat /etc/resolv.conf\n";
        let mut command = sandbox(&fixture, &images, true, script);
        command
            .arg(&fixture.provisioned)
            .arg(&fixture.base)
            .arg(&fixture.third)
            .arg(&fixture.beside)
            .arg(&fixture.other_lab_file)
            .arg(fixture.work.join("made"))
            .arg(fixture.share.join("made"));
        let output = run(command, &images);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let resolver = if fs::read("/etc/resolv.conf").is_ok() {
            "resolver yes"
        } else {
            "resolver no"
        };
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!(
                "provisioned yes\nbase yes\nother-cached-image no\nbeside-the-cache no\n\
                 other-lab no\nwrite-work yes\nwrite-share no\n{resolver}\n"
            )
        );
        assert_eq!(fs::read(fixture.work.join("made")).unwrap(), b"made\n");
        assert!(!fixture.share.join("made").exists());
    }

    #[test]
    fn a_kept_identity_that_differs_from_the_mounted_image_starts_nothing() {
        let fixture = LabFixture::new();
        let marker = fixture.work.join("started");
        let script = "echo started > \"$1\""; // atomic-write: exempt read only after the sandbox has ended
        let other_file_system = File::open("/dev/null").unwrap();
        assert_ne!(
            fs::metadata("/dev/null").unwrap().dev(),
            fs::metadata(&fixture.base).unwrap().dev(),
            "the device change needs an object on another file system"
        );
        let changed: [(usize, File); 3] = [
            (0, File::open(&fixture.third).unwrap()),
            (1, File::open(&fixture.third).unwrap()),
            (1, other_file_system),
        ];
        for (index, other) in changed {
            let images = fixture.images().with_identity_of(index, other);
            let mut command = sandbox(&fixture, &images, true, script);
            command.arg(&marker);
            let output = run(command, &images);
            assert!(
                seeddesk_tool_sandbox::changed(output.status),
                "{index}: {} {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&output.stderr),
                format!("{}\n", seeddesk_tool_sandbox::CHANGED),
                "{index}"
            );
            assert!(!marker.exists(), "{index}: the program ran");
        }
        let images = fixture.images();
        let mut command = sandbox(&fixture, &images, true, script);
        command.arg(&marker);
        let output = run(command, &images);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read(&marker).unwrap(), b"started\n");
    }

    #[test]
    fn the_emulators_control_socket_is_reached_from_outside_its_sandbox() {
        use std::io::{BufRead, BufReader, Read};
        let fixture = LabFixture::new();
        let images = fixture.images();
        let socket = fixture.qmp_folder.join("qmp.sock");
        let script = "import socket, sys\n\
                      server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)\n\
                      server.bind(sys.argv[1])\n\
                      server.listen(1)\n\
                      print('ready', flush=True)\n\
                      connection, _ = server.accept()\n\
                      connection.sendall(b'!')\n\
                      connection.close()\n";
        let command = vm_lab_sandbox(
            &fixture.places(true),
            &images,
            &[
                OsStr::new("/usr/bin/python3"),
                OsStr::new("-I"),
                OsStr::new("-c"),
                OsStr::new(script),
                socket.as_os_str(),
            ],
        )
        .unwrap();
        let mut sandbox = crate::SandboxCommand::from(command);
        for (descriptor, slot) in images.raw_at_slots().unwrap() {
            sandbox.inherit(descriptor, slot);
        }
        sandbox
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = sandbox.spawn_supervised().unwrap();
        drop(sandbox);
        let mut ready = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        if ready != "ready\n" {
            let mut stderr = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut stderr)
                .unwrap();
            let status = crate::wait_observed_child(&mut child).unwrap();
            panic!("the socket never listened ({status}): {stderr}");
        }
        let mut stream = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"!");
        let status = crate::wait_observed_child(&mut child).unwrap();
        assert!(status.success(), "{status}");
    }
}

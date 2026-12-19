//! The graphics access every sandbox the broker starts gives its program.
//!
//! A sandboxed application and the X server of a launch both draw on the
//! machine's graphics cards, so both are given one set: Flatpak's
//! `--device=dri` set, except that the GPU's display (primary) nodes can be
//! seen but not opened, together with the read-only device topology Mesa,
//! libdrm and the vendor drivers read to identify a node's card and the
//! read-only configuration where the GL, EGL, GBM and Vulkan drivers are
//! registered. Without NVIDIA's nodes and its driver registration a program
//! finds only the integrated card.
//!
//! Display nodes (`card*`) stay unopenable for two reasons: any opener can
//! query a display node for the pointer's position and each repaint, and the
//! kernel makes whoever opens a display node the display's master while no
//! program holds it (for example while the person has switched away from
//! SeedDesk's terminal). They remain visible inside a read-only `nodev`
//! `/dev/dri` because NVIDIA's EGL libraries look a card up by its display
//! node's name and give up when it is missing. Wayland and Xwayland clients
//! draw through render nodes: the broker's dma-buf feedback names the render
//! node as the main device (`DmabufOffer::new` and `DmabufFeedbackBuilder::new`
//! in `src/compositor/hardware/outputs.rs`), never a primary node
//! (`adopt_render_node` in `src/compositor/hardware/state.rs`).

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

/// Devices outside /dev/dri bound by Flatpak --device=dri (flatpak_run_add_environment_args in
/// flatpak-run.c) when present; /dev/dri render nodes are bound individually so display nodes stay
/// visible under a nodev mount without being openable.
const GPU_DEVICES: [&str; 9] = [
    "/dev/udmabuf",
    "/dev/mali",
    "/dev/mali0",
    "/dev/umplock",
    "/dev/nvidiactl",
    "/dev/nvidia-modeset",
    "/dev/nvidia-uvm",
    "/dev/nvidia-uvm-tools",
    "/dev/kfd",
];

/// How many numbered NVIDIA cards (`/dev/nvidia0` …) are looked for, as
/// Flatpak looks for them.
const NUMBERED_NVIDIA_DEVICES: u32 = 20;

/// The device topology Mesa, libdrm and the vendor drivers read to identify a
/// device node's card, read-only.
const GPU_SYSFS_PATHS: [&str; 4] = [
    "/sys/dev/char",
    "/sys/class/drm",
    "/sys/bus/pci",
    "/sys/devices",
];

/// Where the GL, EGL, GBM and Vulkan drivers are registered and configured,
/// read-only. NVIDIA's Vulkan and EGL drivers register here rather than
/// below `/usr` on several distributions.
const GPU_CONFIGURATION: [&str; 5] = [
    "/etc/glvnd",
    "/etc/egl",
    "/etc/vulkan",
    "/etc/drirc",
    "/etc/nvidia",
];

#[derive(Debug, PartialEq, Eq)]
pub(super) struct GpuDeviceNode {
    pub(super) source: PathBuf,
    pub(super) destination: PathBuf,
}

/// Flatpak's `--device=dri` set, as far as this machine has it, with only DRM
/// render nodes (`renderD<N>`) bound with device access under `/dev/dri` so
/// display (primary) nodes can be seen but not opened.
pub(super) fn gpu_device_nodes(dev_root: &Path) -> Vec<GpuDeviceNode> {
    let dri_dir = dev_root.join("dri");
    let mut render_names = fs::read_dir(&dri_dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            let suffix = name.strip_prefix("renderD")?;
            if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            fs::metadata(dri_dir.join(name)).ok()?;
            Some(name.to_owned())
        })
        .collect::<Vec<_>>();
    render_names.sort();
    let render_nodes = render_names.into_iter().map(|name| GpuDeviceNode {
        source: dri_dir.join(&name),
        destination: PathBuf::from(format!("/dev/dri/{name}")),
    });

    let numbered = (0..NUMBERED_NVIDIA_DEVICES).map(|card| format!("/dev/nvidia{card}"));
    let other_nodes = GPU_DEVICES
        .iter()
        .map(|device| (*device).to_owned())
        .chain(numbered)
        .filter_map(|device| {
            let relative = device.strip_prefix("/dev/").unwrap_or(&device);
            let source = dev_root.join(relative);
            // Present means present in any form, a dangling link aside,
            // exactly as Flatpak tests for it.
            fs::metadata(&source).ok()?;
            Some(GpuDeviceNode {
                source,
                destination: PathBuf::from(device),
            })
        });
    render_nodes.chain(other_nodes).collect()
}

/// Bubblewrap arguments exposing host graphics cards, driver config, nodev /dev/dri, and sysfs
/// topology; the sandbox must already have its own /dev.
pub(super) fn gpu_bind_arguments(dev_root: &Path) -> Vec<OsString> {
    let mut args = Vec::new();
    let mut bind = |flag: &str, source: &Path, destination: &Path| {
        args.push(OsString::from(flag));
        args.push(source.as_os_str().to_owned());
        args.push(destination.as_os_str().to_owned());
    };
    for path in GPU_CONFIGURATION {
        bind("--ro-bind-try", Path::new(path), Path::new(path));
    }
    let dri_dir = dev_root.join("dri");
    if dri_dir.is_dir() {
        // Bound read-only (which Bubblewrap mounts `nodev`) before the render
        // nodes' `--dev-bind`s so display nodes and `by-path` links stay
        // visible while only render nodes can be opened.
        bind("--ro-bind", &dri_dir, Path::new("/dev/dri"));
    }
    for device in gpu_device_nodes(dev_root) {
        bind("--dev-bind", &device.source, &device.destination);
    }
    for path in GPU_SYSFS_PATHS {
        bind("--ro-bind-try", Path::new(path), Path::new(path));
    }
    args
}

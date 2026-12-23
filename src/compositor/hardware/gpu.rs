use super::*;

/// Where the person's graphics preference is kept, below the configuration
/// directory. Settings writes it; the broker reads it whenever it builds its
/// rendering policy, at startup and when graphics hardware changes.
const PREFERENCE_FILE: &str = "seeddesk/graphics.json";
/// The most of that file read: one short JSON object.
const PREFERENCE_BYTES: u64 = 4096;

/// What the person asked rendering to prefer. A missing, unreadable or
/// unknown preference is the default, throughput.
fn preference_in(document: &str) -> seeddesk_gpu::Preference {
    let chosen = serde_json::from_str::<serde_json::Value>(document)
        .ok()
        .and_then(|value| value.get("prefer")?.as_str().map(str::to_owned));
    match chosen.as_deref() {
        Some("power-saving") => seeddesk_gpu::Preference::PowerSaving,
        _ => seeddesk_gpu::Preference::Performance,
    }
}

fn preference() -> seeddesk_gpu::Preference {
    use std::io::Read;
    let Some(directory) = seeddesk_core::base_directories::Home::Config.of_session() else {
        return seeddesk_gpu::Preference::Performance;
    };
    let Ok(file) = fs::File::open(directory.join(PREFERENCE_FILE)) else {
        return seeddesk_gpu::Preference::Performance;
    };
    let mut document = String::new();
    if file
        .take(PREFERENCE_BYTES)
        .read_to_string(&mut document)
        .is_ok()
    {
        preference_in(&document)
    } else {
        seeddesk_gpu::Preference::Performance
    }
}

/// Rendering preference is independent of which card owns a connector. Keep
/// access to every candidate for clients whose requirements differ from GLES.
#[derive(Default)]
pub(super) struct GpuPolicy {
    pub(super) render_paths: Vec<PathBuf>,
    pub(super) environment: Vec<(String, String)>,
}

impl GpuPolicy {
    pub(super) fn refresh(&mut self) -> bool {
        let previous = self.render_paths.clone();
        let _refresh = performance::span(Phase::GpuPolicyRefresh);
        let instance = seeddesk_gpu::instance();
        let preference = preference();
        // Never let an inherited preference hide or reorder the session policy.
        let adapters = seeddesk_gpu::candidates_preferring(&instance, false, "", preference);
        self.render_paths.clear();
        for adapter in &adapters {
            let info = adapter.get_info();
            if let Some(path) = render_path(&info.device_pci_bus_id) {
                if DrmNode::from_path(&path).is_ok() {
                    self.render_paths.push(path);
                }
            }
        }
        info!(
            event = "gpu_policy",
            policy = match preference {
                seeddesk_gpu::Preference::Performance => "render-throughput",
                seeddesk_gpu::Preference::PowerSaving => "power-saving",
            },
            candidates = adapters.len(),
            render_devices = self.render_paths.len()
        );
        self.environment = launch_environment(
            &seeddesk_gpu::order(&adapters),
            adapters.first().map(|adapter| adapter.get_info()).as_ref(),
            preference,
        );
        self.render_paths != previous
    }
}

pub(super) fn is_selection_variable(name: &str) -> bool {
    matches!(
        name,
        seeddesk_gpu::ORDER_ENV
            | crate::desktop_protocol::CAPTURE_RENDER_NODE_ENV
            | "WGPU_POWER_PREF"
            | "WGPU_ADAPTER_NAME"
            | "DRI_PRIME"
            | "MESA_VK_DEVICE_SELECT"
            | "MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE"
            | "__NV_PRIME_RENDER_OFFLOAD"
            | "__NV_PRIME_RENDER_OFFLOAD_PROVIDER"
            | "__GLX_VENDOR_LIBRARY_NAME"
            | "__VK_LAYER_NV_optimus"
    )
}

fn render_path(pci: &str) -> Option<PathBuf> {
    if !valid_pci_address(pci) {
        return None;
    }
    let mut entries = fs::read_dir(Path::new("/sys/bus/pci/devices").join(pci).join("drm"))
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            let suffix = name.strip_prefix("renderD")?;
            (!suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| Path::new("/dev/dri").join(name))
        })
        .collect::<Vec<_>>();
    entries.sort();
    entries.into_iter().next()
}

fn valid_pci_address(pci: &str) -> bool {
    pci.len() == 12
        && pci.bytes().enumerate().all(|(index, byte)| match index {
            4 | 7 => byte == b':',
            10 => byte == b'.',
            _ => byte.is_ascii_hexdigit(),
        })
}

fn launch_environment(
    order: &str,
    preferred: Option<&seeddesk_gpu::wgpu::AdapterInfo>,
    preference: seeddesk_gpu::Preference,
) -> Vec<(String, String)> {
    let power = match preference {
        seeddesk_gpu::Preference::Performance => "high",
        seeddesk_gpu::Preference::PowerSaving => "low",
    };
    let mut environment = vec![
        (seeddesk_gpu::ORDER_ENV.into(), order.into()),
        ("WGPU_POWER_PREF".into(), power.into()),
    ];
    if let Some(info) = preferred {
        if valid_pci_address(&info.device_pci_bus_id) {
            environment.push((
                "DRI_PRIME".into(),
                format!("pci-{}", info.device_pci_bus_id.replace([':', '.'], "_")),
            ));
        }
        // Reorder, never hide other devices: clients must still be able to
        // reject an incompatible adapter and use the next available one.
        environment.push((
            "MESA_VK_DEVICE_SELECT".into(),
            format!("{:04x}:{:04x}", info.vendor, info.device),
        ));
        if info.vendor == 0x10de {
            environment.push(("__NV_PRIME_RENDER_OFFLOAD".into(), "1".into()));
            environment.push(("__GLX_VENDOR_LIBRARY_NAME".into(), "nvidia".into()));
        }
    }
    environment
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn client_preferences_name_the_ranked_gpu_without_hiding_fallbacks() {
        let info = seeddesk_gpu::wgpu::AdapterInfo {
            vendor: 0x10de,
            device: 0x2204,
            device_pci_bus_id: "0000:03:00.0".into(),
            name: "Discrete fixture".into(),
            device_type: seeddesk_gpu::wgpu::DeviceType::DiscreteGpu,
            driver: "fixture".into(),
            driver_info: String::new(),
            backend: seeddesk_gpu::wgpu::Backend::Vulkan,
            subgroup_min_size: 1,
            subgroup_max_size: 1,
            transient_saves_memory: None,
            limit_bucket: None,
        };
        let env = launch_environment(
            "0000:03:00.0 0000:c5:00.0",
            Some(&info),
            seeddesk_gpu::Preference::Performance,
        )
        .into_iter()
        .collect::<BTreeMap<_, _>>();
        assert_eq!(env["DRI_PRIME"], "pci-0000_03_00_0");
        assert_eq!(env["__NV_PRIME_RENDER_OFFLOAD"], "1");
        assert_eq!(env[seeddesk_gpu::ORDER_ENV], "0000:03:00.0 0000:c5:00.0");
        assert!(!env.contains_key("__VK_LAYER_NV_optimus"));
        assert!(!env.contains_key("MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE"));
        assert!(!valid_pci_address("../../devices"));
        assert_eq!(
            launch_environment("", None, seeddesk_gpu::Preference::Performance).len(),
            2
        );
    }

    #[test]
    fn power_saving_is_asked_for_by_name_and_anything_else_keeps_throughput() {
        use seeddesk_gpu::Preference::{Performance, PowerSaving};
        assert_eq!(preference_in(r#"{"prefer": "power-saving"}"#), PowerSaving);
        assert_eq!(preference_in(r#"{"prefer": "performance"}"#), Performance);
        assert_eq!(preference_in(r#"{"prefer": "sideways"}"#), Performance);
        assert_eq!(preference_in("not json"), Performance);
        assert_eq!(preference_in(""), Performance);
        let env = launch_environment("", None, PowerSaving)
            .into_iter()
            .collect::<BTreeMap<_, _>>();
        assert_eq!(env["WGPU_POWER_PREF"], "low");
    }

    fn adapter(vendor: u32, device: u32, pci: &str) -> seeddesk_gpu::wgpu::AdapterInfo {
        use seeddesk_gpu::wgpu::{AdapterInfo, Backend, DeviceType};
        AdapterInfo {
            vendor,
            device,
            device_pci_bus_id: pci.into(),
            name: "Laptop fixture".into(),
            device_type: DeviceType::Other,
            driver: "fixture".into(),
            driver_info: String::new(),
            backend: Backend::Vulkan,
            subgroup_min_size: 1,
            subgroup_max_size: 1,
            transient_saves_memory: None,
            limit_bucket: None,
        }
    }

    /// A laptop with two cards: programs are sent to whichever ranks first,
    /// and through NVIDIA's offloading only when that is the NVIDIA card.
    #[test]
    fn a_hybrid_laptop_offloads_to_nvidia_only_while_nvidia_ranks_first() {
        use seeddesk_gpu::Preference::{Performance, PowerSaving};
        const INTEGRATED: &str = "0000:00:02.0";
        const DISCRETE: &str = "0000:01:00.0";
        const NVIDIA_OFFLOAD: [&str; 2] =
            ["__NV_PRIME_RENDER_OFFLOAD", "__GLX_VENDOR_LIBRARY_NAME"];
        let intel = adapter(0x8086, 0x46a6, INTEGRATED);
        let nvidia = adapter(0x10de, 0x2520, DISCRETE);
        let amd_integrated = adapter(0x1002, 0x1681, INTEGRATED);
        let amd_discrete = adapter(0x1002, 0x73ff, DISCRETE);
        for (preference, first, second, prime, select, offload, power) in [
            (
                Performance,
                &nvidia,
                &intel,
                "pci-0000_01_00_0",
                "10de:2520",
                true,
                "high",
            ),
            (
                PowerSaving,
                &intel,
                &nvidia,
                "pci-0000_00_02_0",
                "8086:46a6",
                false,
                "low",
            ),
            (
                Performance,
                &amd_discrete,
                &amd_integrated,
                "pci-0000_01_00_0",
                "1002:73ff",
                false,
                "high",
            ),
            (
                PowerSaving,
                &amd_integrated,
                &nvidia,
                "pci-0000_00_02_0",
                "1002:1681",
                false,
                "low",
            ),
        ] {
            let order = format!("{} {}", first.device_pci_bus_id, second.device_pci_bus_id);
            let env = launch_environment(&order, Some(first), preference)
                .into_iter()
                .collect::<BTreeMap<_, _>>();
            assert_eq!(env["DRI_PRIME"], prime);
            assert_eq!(env["MESA_VK_DEVICE_SELECT"], select);
            assert_eq!(env["WGPU_POWER_PREF"], power);
            assert_eq!(
                env[seeddesk_gpu::ORDER_ENV],
                order,
                "both cards stay usable"
            );
            for name in NVIDIA_OFFLOAD {
                assert_eq!(env.contains_key(name), offload, "{name} for {select}");
            }
            // A session started from a terminal that set any of these must
            // not hand its programs both choices.
            for name in env.keys() {
                assert!(is_selection_variable(name), "{name} is inherited");
            }
        }
        for name in NVIDIA_OFFLOAD {
            assert!(is_selection_variable(name), "{name} is inherited");
        }
    }

    /// A card on no PCI bus, as on many ARM boards, is still preferred by its
    /// identity, and no malformed address reaches a program.
    #[test]
    fn a_card_without_a_pci_address_is_named_by_its_identity_alone() {
        for pci in ["", "0000:01:00", "0000:01:00.0 ", "pci-0000_01_00_0"] {
            let env = launch_environment(
                "",
                Some(&adapter(0x1002, 0x73ff, pci)),
                seeddesk_gpu::Preference::Performance,
            )
            .into_iter()
            .collect::<BTreeMap<_, _>>();
            assert!(!env.contains_key("DRI_PRIME"), "{pci:?}");
            assert_eq!(env["MESA_VK_DEVICE_SELECT"], "1002:73ff");
        }
    }
}

//! Shared rendering policy: wgpu PowerPreference only sorts adapter classes, so Performance
//! enumerates and benchmarks hardware without a surface (without demoting non-presenting devices)
//! before trying renderer requirements.
//! Preference::PowerSaving puts integrated adapters first and skips measurement so an unneeded
//! discrete adapter is not woken.
use std::{
    collections::BTreeMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

pub use wgpu;

pub const ORDER_ENV: &str = "SEEDDESK_GPU_ORDER";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Preference {
    #[default]
    Performance,
    /// An integrated adapter before any other, so a discrete one can rest.
    PowerSaving,
}

pub fn instance() -> wgpu::Instance {
    static INSTANCE: OnceLock<wgpu::Instance> = OnceLock::new();
    INSTANCE
        .get_or_init(|| wgpu::Instance::new(instance_descriptor()))
        .clone()
}

/// Expose non-compliant adapters because Mesa Haswell/Ivy Bridge Vulkan drivers omit conformance
/// version and wgpu would hide them.
fn instance_descriptor() -> wgpu::InstanceDescriptor {
    let defaults = wgpu::InstanceDescriptor::new_without_display_handle();
    wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        flags: defaults.flags | wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER,
        ..defaults
    }
}

/// The flags [`instance`] is created with, which wgpu does not answer:
/// what its shader compilation depends on, read where it must be repeated.
pub fn instance_flags() -> wgpu::InstanceFlags {
    instance_descriptor().flags
}

/// Stable PCI identity where available, otherwise a lossless adapter identity.
pub fn identity(info: &wgpu::AdapterInfo) -> String {
    if !info.device_pci_bus_id.is_empty() {
        return info.device_pci_bus_id.clone();
    }
    let description = format!(
        "{}:{}:{}:{}:{}",
        info.vendor, info.device, info.name, info.driver, info.driver_info
    );
    description
        .bytes()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Clone, Debug)]
struct Rank {
    identity: String,
    software: bool,
    integrated: bool,
    elapsed: Option<Duration>,
}

fn sort_ranks(ranks: &mut [Rank], session_order: &str, preference: Preference) {
    let order: Vec<_> = session_order.split_whitespace().collect();
    ranks.sort_by_key(|rank| {
        (
            rank.software,
            preference == Preference::PowerSaving && !rank.integrated,
            order
                .iter()
                .position(|id| *id == rank.identity)
                .unwrap_or(usize::MAX),
            rank.elapsed.is_none(),
            rank.elapsed.unwrap_or(Duration::MAX),
            rank.identity.clone(),
        )
    });
}

/// Hardware first, fastest measured first; CPU Vulkan is test-only opt-in.
/// A failed probe stays available last: the caller's own device requirements
/// remain authoritative, and every rejection is reported at its call site.
pub fn candidates(instance: &wgpu::Instance, allow_software: bool) -> Vec<wgpu::Adapter> {
    let order = std::env::var(ORDER_ENV).unwrap_or_default();
    candidates_with_order(instance, allow_software, &order)
}

pub fn candidates_with_order(
    instance: &wgpu::Instance,
    allow_software: bool,
    order: &str,
) -> Vec<wgpu::Adapter> {
    candidates_preferring(instance, allow_software, order, Preference::Performance)
}

pub fn candidates_preferring(
    instance: &wgpu::Instance,
    allow_software: bool,
    order: &str,
    preference: Preference,
) -> Vec<wgpu::Adapter> {
    static SCORES: OnceLock<Mutex<BTreeMap<String, Option<Duration>>>> = OnceLock::new();
    let mut adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
    adapters.retain(|adapter| {
        allow_software || adapter.get_info().device_type != wgpu::DeviceType::Cpu
    });
    adapters.sort_by_key(|adapter| {
        let info = adapter.get_info();
        (identity(&info), info.driver, info.driver_info, info.name)
    });
    // Probe serially, including across simultaneous window initializations.
    let mut scores = SCORES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let hardware_count = adapters
        .iter()
        .filter(|adapter| adapter.get_info().device_type != wgpu::DeviceType::Cpu)
        .count();
    let mut ranks = Vec::new();
    for adapter in &adapters {
        let info = adapter.get_info();
        let id = identity(&info);
        let software = info.device_type == wgpu::DeviceType::Cpu;
        let elapsed = if !software
            && preference == Preference::Performance
            && hardware_count > 1
            && !order.split_whitespace().any(|entry| entry == id)
        {
            *scores
                .entry(id.clone())
                .or_insert_with(|| match measure(adapter) {
                    Ok(duration) => {
                        eprintln!(
                            "gpu_rank adapter={} pci={} render_ns={}",
                            info.name,
                            info.device_pci_bus_id,
                            duration.as_nanos()
                        );
                        Some(duration)
                    }
                    Err(error) => {
                        eprintln!("gpu_rank_unavailable adapter={} reason={error}", info.name);
                        None
                    }
                })
        } else {
            None
        };
        ranks.push(Rank {
            identity: id,
            software,
            integrated: info.device_type == wgpu::DeviceType::IntegratedGpu,
            elapsed,
        });
    }
    sort_ranks(&mut ranks, order, preference);
    adapters.sort_by_key(|adapter| {
        ranks
            .iter()
            .position(|rank| rank.identity == identity(&adapter.get_info()))
            .unwrap_or(usize::MAX)
    });
    adapters
}

/// The broker publishes one ordering, rather than each client measuring under
/// a different load. Device opening and compatibility are still checked locally.
pub fn order(adapters: &[wgpu::Adapter]) -> String {
    adapters
        .iter()
        .map(|adapter| identity(&adapter.get_info()))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn try_in_order<T, R>(
    candidates: impl IntoIterator<Item = T>,
    mut open: impl FnMut(T) -> Result<R, String>,
) -> Result<R, String> {
    let mut failures = Vec::new();
    for candidate in candidates {
        match open(candidate) {
            Ok(opened) => return Ok(opened),
            Err(reason) => {
                eprintln!("gpu_candidate_rejected reason={reason}");
                failures.push(reason);
            }
        }
    }
    Err(format!(
        "no compatible graphics device could be opened: {}",
        failures.join("; ")
    ))
}

/// Execute real fragment work and blending, wait for completion, then compare
/// medians. Compilation and allocation are outside the timed interval. This is
/// a declared rendering workload, not a claim about every possible GPU task.
fn measure(adapter: &wgpu::Adapter) -> Result<Duration, String> {
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("SeedDesk GPU selection"),
        ..Default::default()
    }))
    .map_err(|error| error.to_string())?;
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("SeedDesk GPU selection"),
        source: wgpu::ShaderSource::Wgsl(include_str!("rank.wgsl").into()),
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("SeedDesk GPU selection"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vertex"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fragment"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba8Unorm,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    });
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("SeedDesk GPU selection"),
        size: wgpu::Extent3d {
            width: 1024,
            height: 1024,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let mut samples = Vec::new();
    for iteration in 0..6 {
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("SeedDesk GPU selection"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&pipeline);
            for _ in 0..8 {
                pass.draw(0..3, 0..1);
            }
        }
        let commands = encoder.finish();
        // A measurement on the real device, which is the whole point of it:
        // this crate cannot reach `seeddesk::clock` (the root library
        // depends on it), and no headless test has a GPU to rank.
        #[allow(clippy::disallowed_methods)]
        let start = Instant::now();
        let submission = queue.submit([commands]);
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(Duration::from_secs(5)),
            })
            .map_err(|error| error.to_string())?;
        if iteration > 0 {
            #[allow(clippy::disallowed_methods)]
            samples.push(start.elapsed());
        }
    }
    samples.sort();
    Ok(samples[samples.len() / 2])
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rank(id: &str, nanos: u64, software: bool) -> Rank {
        Rank {
            identity: id.into(),
            elapsed: Some(Duration::from_nanos(nanos)),
            software,
            integrated: false,
        }
    }
    #[test]
    fn power_saving_puts_integrated_hardware_first_without_measuring() {
        let integrated = Rank {
            identity: "integrated".into(),
            elapsed: None,
            software: false,
            integrated: true,
        };
        let mut ranks = vec![
            rank("discrete", 100, false),
            rank("cpu", 1, true),
            integrated.clone(),
        ];
        sort_ranks(&mut ranks, "", Preference::PowerSaving);
        assert_eq!(
            ranks
                .iter()
                .map(|rank| rank.identity.as_str())
                .collect::<Vec<_>>(),
            ["integrated", "discrete", "cpu"]
        );
        let mut ranks = vec![rank("discrete", 100, false), integrated];
        sort_ranks(&mut ranks, "", Preference::Performance);
        assert_eq!(
            ranks[0].identity, "discrete",
            "the default stays throughput"
        );
    }
    #[test]
    fn throughput_beats_enumeration_and_software_never_beats_hardware() {
        let mut ranks = vec![
            rank("slow", 400, false),
            rank("cpu", 1, true),
            rank("fast", 100, false),
        ];
        sort_ranks(&mut ranks, "", Preference::Performance);
        assert_eq!(
            ranks
                .iter()
                .map(|rank| rank.identity.as_str())
                .collect::<Vec<_>>(),
            ["fast", "slow", "cpu"]
        );
    }
    #[test]
    fn session_order_survives_load_changes_and_missing_devices() {
        let mut ranks = vec![rank("second", 1, false), rank("first", 400, false)];
        sort_ranks(&mut ranks, "absent first second", Preference::Performance);
        assert_eq!(ranks[0].identity, "first");
        ranks.remove(0);
        sort_ranks(&mut ranks, "absent first second", Preference::Performance);
        assert_eq!(ranks[0].identity, "second");
    }
    #[test]
    fn equal_measurements_have_stable_device_ties() {
        let mut ranks = vec![rank("b", 1, false), rank("a", 1, false)];
        sort_ranks(&mut ranks, "", Preference::Performance);
        assert_eq!(ranks[0].identity, "a");
    }

    #[test]
    fn incompatible_or_unavailable_hardware_falls_through_without_reordering() {
        let mut attempts = Vec::new();
        let result = try_in_order(["fast", "medium", "slow"], |gpu| {
            attempts.push(gpu);
            match gpu {
                "fast" => Err("required feature missing".into()),
                "medium" => Err("device removed".into()),
                _ => Ok(gpu),
            }
        });
        assert_eq!(result.unwrap(), "slow");
        assert_eq!(attempts, ["fast", "medium", "slow"]);
        let mut attempts = 0;
        assert_eq!(
            try_in_order([1, 2], |gpu| {
                attempts += 1;
                Ok(gpu)
            })
            .unwrap(),
            1
        );
        assert_eq!(attempts, 1);
    }

    #[test]
    fn drivers_without_a_conformance_version_reach_the_ranking() {
        let descriptor = instance_descriptor();
        assert_eq!(descriptor.backends, wgpu::Backends::VULKAN);
        assert!(descriptor
            .flags
            .contains(wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER));
        // Only that exposure changes: debugging and validation stay wgpu's.
        assert_eq!(
            descriptor.flags - wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER,
            wgpu::InstanceDescriptor::new_without_display_handle().flags
                - wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER
        );
        assert_eq!(instance_flags(), descriptor.flags);
    }

    #[test]
    fn rendering_measurement_submits_real_work_on_an_available_adapter() {
        let instance = instance();
        let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        let adapter = adapters.first().expect(
            "Vulkan rendering tests require the Vulkan loader and Mesa lavapipe software driver",
        );
        assert!(
            measure(adapter).expect("available Vulkan adapter runs the ranking shader")
                > Duration::ZERO
        );
    }
}

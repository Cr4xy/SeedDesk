//! Prints public Wayland output names, current modes, and logical rectangles as one JSON line for
//! VM harness and Mutator interactive-VM pixel-to-pointer mapping.

use anyhow::{ensure, Context, Result};
use serde::Serialize;
use smithay_client_toolkit::{output::OutputState, registry::RegistryState};
use wayland_client::{globals::registry_queue_init, Connection};

use crate::fixture_probe;

/// The public-output geometry the interactive VM controller maps snapshot
/// pixels through. This is deliberately only display geometry: it identifies
/// no surface or window and reads no application state.
#[derive(Debug, Serialize)]
struct OutputPointerSpaceReport {
    schema: u32,
    outputs: Vec<OutputPointerSpace>,
}

#[derive(Debug, Serialize)]
struct OutputPointerSpace {
    name: String,
    snapshot: OutputSize,
    guest_rectangle: OutputRectangle,
}

#[derive(Debug, Serialize)]
struct OutputSize {
    width: u32,
    height: u32,
}

#[derive(Debug, Serialize)]
struct OutputRectangle {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

struct OutputLayoutProbe {
    registry_state: RegistryState,
    output_state: OutputState,
}

fixture_probe::impl_probe_registry!(OutputLayoutProbe; OutputState);

pub(crate) fn run() -> Result<()> {
    let connection = Connection::connect_to_env().context("connect to SeedDesk Wayland")?;
    let (globals, mut event_queue) =
        registry_queue_init(&connection).context("enumerate SeedDesk Wayland globals")?;
    let qh = event_queue.handle();
    let mut probe = OutputLayoutProbe {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
    };
    // OutputState binds every wl_output found in the first registry roundtrip;
    // this one receives each output's wl_output and xdg-output descriptions.
    event_queue
        .roundtrip(&mut probe)
        .context("read SeedDesk output geometry")?;

    let mut outputs = Vec::new();
    for output in probe.output_state.outputs() {
        let info = probe
            .output_state
            .info(&output)
            .context("a SeedDesk output has no public description")?;
        let name = info.name.context("a SeedDesk output has no public name")?;
        let (x, y) = info
            .logical_position
            .context("a SeedDesk output has no logical position")?;
        let (logical_width, logical_height) = info
            .logical_size
            .context("a SeedDesk output has no logical size")?;
        ensure!(
            logical_width > 0 && logical_height > 0,
            "a SeedDesk output has an empty logical rectangle"
        );
        let current_modes = info
            .modes
            .iter()
            .filter(|mode| mode.current)
            .collect::<Vec<_>>();
        ensure!(
            current_modes.len() == 1,
            "a SeedDesk output has {} current modes",
            current_modes.len()
        );
        let (snapshot_width, snapshot_height) = current_modes[0].dimensions;
        ensure!(
            snapshot_width > 0 && snapshot_height > 0,
            "a SeedDesk output has an empty current mode"
        );
        outputs.push(OutputPointerSpace {
            name,
            snapshot: OutputSize {
                width: u32::try_from(snapshot_width).context("output width exceeds u32")?,
                height: u32::try_from(snapshot_height).context("output height exceeds u32")?,
            },
            guest_rectangle: OutputRectangle {
                x,
                y,
                width: u32::try_from(logical_width).context("logical output width exceeds u32")?,
                height: u32::try_from(logical_height)
                    .context("logical output height exceeds u32")?,
            },
        });
    }
    outputs.sort_by(|left, right| left.name.cmp(&right.name));
    ensure!(!outputs.is_empty(), "SeedDesk advertises no visible output");
    println!(
        "{}",
        serde_json::to_string(&OutputPointerSpaceReport { schema: 1, outputs })
            .context("encode SeedDesk output geometry")?
    );
    Ok(())
}

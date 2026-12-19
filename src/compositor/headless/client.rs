//! A real Wayland client of a headless session, on a thread of its own.
//!
//! It connects to the session's listening socket like any program would and
//! reads what every client is told about the displays: each `wl_output`'s
//! name and current mode, and its `xdg_output` logical rectangle. This is the
//! same description the VM layer's `seeddesk-wayland-probe --output-layout`
//! reads, so a scenario observes a display change exactly where a client
//! does, rather than in the broker's own records of it.

use super::*;
use ::wayland_client::{globals::registry_queue_init, protocol::wl_output, Connection};
use smithay_client_toolkit::{
    delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ClientOutput {
    pub(super) name: String,
    /// The mode it is scanning out, in device pixels.
    pub(super) mode: (i32, i32),
    pub(super) refresh_mhz: i32,
    pub(super) transform: wl_output::Transform,
    /// The whole-number scale `wl_output.scale` states: the render scale
    /// rounded up, which is what a client without fractional scaling draws
    /// its buffers at.
    pub(super) scale: i32,
    pub(super) logical: Rect,
}

struct OutputReader {
    registry_state: RegistryState,
    output_state: OutputState,
}

impl OutputHandler for OutputReader {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _: &Connection,
        _: &::wayland_client::QueueHandle<Self>,
        _: wl_output::WlOutput,
    ) {
    }

    fn update_output(
        &mut self,
        _: &Connection,
        _: &::wayland_client::QueueHandle<Self>,
        _: wl_output::WlOutput,
    ) {
    }

    fn output_destroyed(
        &mut self,
        _: &Connection,
        _: &::wayland_client::QueueHandle<Self>,
        _: wl_output::WlOutput,
    ) {
    }
}

impl ProvidesRegistryState for OutputReader {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState];
}

smithay_client_toolkit::delegate_dispatch2!(OutputReader);
delegate_registry!(OutputReader);

fn read_outputs(socket: &Path) -> Result<Vec<ClientOutput>> {
    let stream = UnixStream::connect(socket).context("connect to the headless session")?;
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<OutputReader>(&connection)?;
    let handle = queue.handle();
    let mut reader = OutputReader {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &handle),
    };
    // First roundtrip binds outputs; second delivers their wl_output and xdg_output state.
    queue.roundtrip(&mut reader)?;
    queue.roundtrip(&mut reader)?;
    let mut outputs = Vec::new();
    for output in reader.output_state.outputs() {
        let info = reader
            .output_state
            .info(&output)
            .context("an output has no description")?;
        let (x, y) = info
            .logical_position
            .context("an output has no logical position")?;
        let (width, height) = info.logical_size.context("an output has no logical size")?;
        let current = info
            .modes
            .iter()
            .filter(|mode| mode.current)
            .map(|mode| (mode.dimensions, mode.refresh_rate))
            .collect::<Vec<_>>();
        ensure!(
            current.len() == 1,
            "an output has {} current modes",
            current.len()
        );
        outputs.push(ClientOutput {
            name: info.name.context("an output has no name")?,
            mode: current[0].0,
            refresh_mhz: current[0].1,
            transform: info.transform,
            scale: info.scale_factor,
            logical: Rect {
                x,
                y,
                width,
                height,
            },
        });
    }
    outputs.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(outputs)
}

impl HeadlessSession {
    pub(super) fn client_outputs(&mut self) -> Vec<ClientOutput> {
        let socket = self.socket().to_path_buf();
        let reader = std::thread::Builder::new()
            .name("headless-output-client".to_owned())
            .spawn(move || read_outputs(&socket))
            .expect("start the output client");
        self.wait_for("a client to read the displays", |_| reader.is_finished());
        reader
            .join()
            .expect("the output client panicked")
            .unwrap_or_else(|error| panic!("the output client failed: {error:#}"))
    }
}

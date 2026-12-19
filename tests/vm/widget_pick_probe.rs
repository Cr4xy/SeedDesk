//! Wayland client for modal semantic widget picking (also used by Mutator draft attachments):
//! SeedDesk owns hit testing, provider queries, hierarchy validation, and swallows the confirming
//! click.

use std::{path::PathBuf, time::Duration};

use anyhow::{bail, ensure, Context, Result};
use seeddesk::widget_inspection::{
    validate_widget_selection, WidgetSelection, MAX_WIDGET_INSPECTION_BYTES,
};
use seeddesk_protocol_clients::widget_inspector::{
    seeddesk_widget_inspector_manager_v1::SeeddeskWidgetInspectorManagerV1 as WidgetInspectorManager,
    seeddesk_widget_pick_v1::{self, SeeddeskWidgetPickV1 as WidgetPick},
};
use wayland_client::{
    globals::{registry_queue_init, GlobalListContents},
    protocol::wl_registry::WlRegistry,
    Connection, Dispatch, Proxy, QueueHandle,
};

use crate::fixture_probe::probe_support;

/// Default 20s pick timeout; callers with an outer deadline pass remaining time via
/// --timeout-seconds because a paused VM guest keeps its clocks and a fixed wait expires
/// immediately on resume.
const DEFAULT_PICK_TIMEOUT: Duration = Duration::from_secs(20);
const WIDGET_PICK: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("vm_probe.widget_pick");

struct WidgetPickProbe {
    state_directory: PathBuf,
    parts: String,
    finished: bool,
    failure: Option<String>,
}

impl WidgetPickProbe {
    fn finish_selection(&mut self, payload: String) {
        let result = (|| -> Result<()> {
            ensure!(
                self.parts.len().saturating_add(payload.len()) <= MAX_WIDGET_INSPECTION_BYTES,
                "widget selection exceeds its byte limit"
            );
            let payload = std::mem::take(&mut self.parts) + &payload;
            let selection: WidgetSelection =
                serde_json::from_str(&payload).context("decode widget selection")?;
            validate_widget_selection(&selection).context("validate widget selection")?;
            let encoded = serde_json::to_vec(&selection).context("encode widget selection")?;
            seeddesk_atomic_file::write(self.state_directory.join("selection.json"), encoded)
                .context("write widget selection")?;
            Ok(())
        })();
        if let Err(error) = result {
            self.failure = Some(format!("{error:#}"));
        }
        self.finished = true;
    }

    fn cancel(&mut self, reason: &str) {
        if let Err(error) = seeddesk_atomic_file::write(
            self.state_directory.join("cancelled"),
            probe_support::bounded_utf8(reason, 512),
        ) {
            self.failure = Some(format!("write widget-pick cancellation: {error}"));
        }
        self.finished = true;
    }
}

wayland_client::delegate_noop!(WidgetPickProbe: ignore WidgetInspectorManager);

impl Dispatch<WlRegistry, GlobalListContents> for WidgetPickProbe {
    fn event(
        _state: &mut Self,
        _proxy: &WlRegistry,
        _event: <WlRegistry as Proxy>::Event,
        _data: &GlobalListContents,
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WidgetPick, ()> for WidgetPickProbe {
    fn event(
        state: &mut Self,
        _proxy: &WidgetPick,
        event: seeddesk_widget_pick_v1::Event,
        _data: &(),
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
    ) {
        match event {
            seeddesk_widget_pick_v1::Event::PickedChunk { part } => {
                if state.parts.len().saturating_add(part.len()) > MAX_WIDGET_INSPECTION_BYTES {
                    state.failure = Some("widget selection exceeds its byte limit".to_owned());
                    state.finished = true;
                } else {
                    state.parts.push_str(&part);
                }
            }
            seeddesk_widget_pick_v1::Event::Picked { payload } => {
                state.finish_selection(payload);
            }
            seeddesk_widget_pick_v1::Event::Cancelled { reason } => state.cancel(&reason),
            _ => {}
        }
    }
}

fn arguments() -> Result<(PathBuf, Duration)> {
    let mut arguments = std::env::args().skip(1);
    ensure!(
        arguments.next().as_deref() == Some("--widget-pick"),
        "widget pick mode was not selected"
    );
    ensure!(
        arguments.next().as_deref() == Some("--state-directory"),
        "missing --state-directory"
    );
    let directory = PathBuf::from(
        arguments
            .next()
            .context("missing widget-pick state directory")?,
    );
    let timeout = match arguments.next().as_deref() {
        None => DEFAULT_PICK_TIMEOUT,
        Some("--timeout-seconds") => {
            let seconds = arguments
                .next()
                .context("missing widget-pick timeout")?
                .parse::<u64>()
                .context("the widget-pick timeout is not a number of seconds")?;
            ensure!(seconds > 0, "a widget-pick timeout of zero seconds");
            Duration::from_secs(seconds)
        }
        Some(_) => bail!("unexpected widget-pick argument"),
    };
    ensure!(
        arguments.next().is_none(),
        "unexpected widget-pick argument"
    );
    probe_support::ensure_state_directory(&directory, "widget-pick")?;
    Ok((directory, timeout))
}

pub fn run() -> Result<()> {
    let (state_directory, timeout) = arguments()?;
    let result = pick(&state_directory, timeout);
    if let Err(error) = &result {
        // Whoever waits for this probe learns that it ended, and why, rather
        // than waiting for a picker its exit already cancelled.
        let _ = seeddesk_atomic_file::write(
            state_directory.join("error"),
            probe_support::bounded_utf8(&format!("{error:#}"), 512),
        );
        let _ = seeddesk_atomic_file::write(state_directory.join("finished"), b"finished\n");
    }
    result
}

fn pick(state_directory: &std::path::Path, timeout: Duration) -> Result<()> {
    let connection = Connection::connect_to_env().context("connect to SeedDesk Wayland")?;
    let (globals, mut event_queue) =
        registry_queue_init(&connection).context("enumerate SeedDesk Wayland globals")?;
    let queue = event_queue.handle();
    let manager = globals
        .bind::<WidgetInspectorManager, _, _>(&queue, 1..=4, ())
        .context("SeedDesk does not advertise widget inspection")?;
    let pick = manager.pick(&queue, ());
    connection.flush().context("start the widget pick")?;
    seeddesk_atomic_file::write(state_directory.join("ready"), b"ready\n")
        .context("write widget-pick ready marker")?;

    let mut probe = WidgetPickProbe {
        state_directory: state_directory.to_path_buf(),
        parts: String::new(),
        finished: false,
        failure: None,
    };
    let answer = WIDGET_PICK.within(timeout);
    loop {
        event_queue
            .dispatch_pending(&mut probe)
            .context("dispatch widget-pick events")?;
        if probe.finished {
            break;
        }
        event_queue.flush().context("send widget-pick requests")?;
        // Waiting on the connection rather than in a blocking dispatch keeps
        // the probe's own deadline ahead of the controller's outer timeout.
        if let Some(read) = event_queue.prepare_read() {
            let readable = seeddesk_wait::ready(
                read.connection_fd(),
                seeddesk_wait::Interest::Readable,
                &answer,
            )
            .context("wait for the widget pick")?;
            ensure!(readable, "widget pick timed out");
            read.read().context("read widget-pick events")?;
        }
    }
    pick.destroy();
    manager.destroy();
    connection.flush().context("finish the widget pick")?;
    let failure = probe.failure.take();
    let error_write = failure.as_ref().map(|failure| {
        seeddesk_atomic_file::write(
            state_directory.join("error"),
            probe_support::bounded_utf8(failure, 512),
        )
    });
    seeddesk_atomic_file::write(state_directory.join("finished"), b"finished\n")
        .context("write widget-pick completion marker")?;
    if let Some(result) = error_write {
        result.context("write widget-pick error marker")?;
    }
    if let Some(failure) = failure {
        bail!(failure);
    }
    Ok(())
}

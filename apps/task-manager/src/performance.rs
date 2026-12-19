//! Task Manager's opt-in performance workloads.
//!
//! Nothing here runs in the app's ordinary gate: every workload is
//! `#[ignore]`d, and `cargo test` selects none of them without `--ignored`.
//! Run one through the repository harness:
//!
//! ```sh
//! python3 scripts/performance.py list task-manager
//! python3 scripts/performance.py run --select task-manager --scales 1 4
//! ```

use std::sync::mpsc;

use seeddesk_app_ui::performance;
use seeddesk_app_window::shell::calloop::channel;

use crate::app::History;
use crate::record::{self, HistoryChange};
use crate::system::{Machine, Memory, ProcessReading, ProcessTable};
use crate::test_support::{open_window_with, process, task_manager, unmeasured_app};
use crate::{theme, worker, TaskManager};

/// Buffer pixels per logical pixel (4K at 200%).
const SCALE: i32 = 2;

/// Processes at scale 1 (scale 4 produces 400 processes, matching a busy desktop).
const BASE_PROCESSES: usize = 100;

fn synthetic_processes(count: usize) -> Vec<ProcessReading> {
    (0..count)
        .map(|index| {
            let pid = i32::try_from(index + 100).expect("pid fits i32");
            let name = format!("worker-{index:03}");
            let load = f64::from(u32::try_from(index % 40).unwrap_or(0)) / 100.0;
            let memory = u64::try_from(index + 1).unwrap_or(1) * 4 * 1024 * 1024;
            let threads = u32::try_from((index % 16) + 1).unwrap_or(1);
            process(pid, &name, load, memory, threads)
        })
        .collect()
}

fn snapshot_for(
    request: worker::SampleRequest,
    processes: &[ProcessReading],
    threads: u64,
    taken: u64,
) -> worker::Snapshot {
    let machine = Machine {
        cpu_load: Some(0.25),
        memory: Memory {
            total: 32 * 1024 * 1024 * 1024,
            available: 20 * 1024 * 1024 * 1024,
            ..Memory::default()
        },
        ..Machine::default()
    };
    worker::Snapshot {
        history: HistoryChange {
            base: request.history_base,
            revision: request.history_base,
            reset: false,
            appended: Vec::new(),
            evicted: Vec::new(),
        },
        request,
        machine: Some(machine),
        taken: Some(taken),
        table_available: true,
        prepared: None,
        busiest: None,
        disk_history: History::new(),
        table: ProcessTable {
            rows: processes.to_vec(),
            threads,
            ..ProcessTable::default()
        },
        stalls: None,
        fault: None,
        remote: None,
        machines: worker::MachinesAnswer::default(),
        installer: None,
    }
}

/// Runs one 1 Hz refresh cycle through the real window/shell with a screen reader active; scale
/// multiplies table process count.
#[test]
#[ignore = "opt-in performance workload"]
fn refresh_cycle_with_screen_reader() {
    let count = BASE_PROCESSES * performance::scale();
    let processes = synthetic_processes(count);
    let threads: u64 = processes
        .iter()
        .map(|row| u64::from(row.process.threads))
        .sum();
    let (sample_sender, samples) = mpsc::sync_channel(1);
    let taken = record::now_seconds();
    let mut window = open_window_with(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT, |_, id| {
        let mut app = unmeasured_app();
        app.hold_wall_seconds(taken);
        app.reading.processes = processes.clone();
        app.reading.threads = threads;
        app.measured();
        app.rebuild();
        TaskManager {
            worker: Some(worker::Client::stepped(Some(sample_sender), None)),
            ..task_manager(id, app)
        }
    });
    window.set_scale(SCALE);
    window.screen_reader();

    // Drain any initial sample request queued before measuring steady-state ticks.
    if let Ok(initial) = samples.try_recv() {
        let answer =
            worker::Answer::Sample(Box::new(snapshot_for(initial, &processes, threads, taken)));
        window.with(|manager, desk| {
            manager.worker_event(channel::Event::Msg(answer), desk);
            desk.redraw(manager.window);
        });
    }

    performance::measure(
        || {
            let painted_before = window.painted();
            let described_before = window.described();
            window.with(|manager, desk| manager.refresh_timer(desk));
            let request = samples
                .try_recv()
                .expect("refresh timer submits one sample request");
            let answer =
                worker::Answer::Sample(Box::new(snapshot_for(request, &processes, threads, taken)));
            window.with(|manager, desk| {
                manager.worker_event(channel::Event::Msg(answer), desk);
                desk.redraw(manager.window);
            });
            let painted = window.painted() - painted_before;
            let described = window.described() - described_before;
            assert_eq!(painted, 1, "each reading paints one frame");
            assert_eq!(described, 1, "each reading describes the window once");
            painted + described
        },
        count,
    );
}

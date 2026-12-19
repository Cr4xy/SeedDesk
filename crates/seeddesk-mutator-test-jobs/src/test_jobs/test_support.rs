//! Test helpers for SDScheduler IPC status and run-history index fixtures.
use super::*;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub struct SdSchedulerTestServer {
    socket: PathBuf,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for SdSchedulerTestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::os::unix::net::UnixStream::connect(&self.socket);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_file(&self.socket);
    }
}

pub fn serve_sdscheduler_status(shared: &Path, reply: Value) -> SdSchedulerTestServer {
    let socket = sdscheduler_ipc::repo_socket_path(shared);
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let payload = format!("{}\n", serde_json::to_string(&reply).unwrap());
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming() {
            if stop_flag.load(Ordering::SeqCst) {
                break;
            }
            let Ok(mut stream) = stream else {
                break;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let _ = stream.write_all(payload.as_bytes());
        }
    });
    SdSchedulerTestServer {
        socket,
        stop,
        handle: Some(handle),
    }
}

pub fn new_run_row(run: &str, job: &str, machine: &str, end_ms: i64, seconds: f64) -> Value {
    json!({
        "run": run,
        "job": job,
        "machine": machine,
        "host": null,
        "outcome": "passed",
        "start_ms": end_ms - (seconds * 1000.0) as i64,
        "end_ms": end_ms,
        "restored": false,
        "imported": false,
        "owner": "chat",
        "commit": "abc",
        "metrics": {"seconds": seconds, "cpu_seconds": seconds * 2.0, "average_cpus": 2.0}
    })
}

fn runner_history_dir(history_dir: &Path, machine: &str) -> PathBuf {
    if machine.is_empty() || machine == crate::gate_runners::LOCAL_VENUE {
        history_dir.join("local")
    } else {
        history_dir.join(format!("server`{machine}`"))
    }
}

/// Write real `SDScheduler` CSV history files under `<shared>/sdscheduler/history/`.
pub fn publish_run_index(
    shared: &Path,
    _store: &str,
    rows: &[Value],
    latest: &[Value],
    _measurements: Value,
) {
    let history_dir = sdscheduler_ipc::history_dir(shared);
    let _ = std::fs::remove_dir_all(&history_dir);
    std::fs::create_dir_all(&history_dir).unwrap();
    let source = if rows.is_empty() { latest } else { rows };
    let mut grouped: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for row in source {
        let Some(job) = row.get("job").and_then(Value::as_str) else {
            continue;
        };
        let machine = row
            .get("machine")
            .and_then(Value::as_str)
            .unwrap_or(crate::gate_runners::LOCAL_VENUE)
            .to_owned();
        let timestamp_ms = row
            .get("end_ms")
            .and_then(Value::as_i64)
            .map(|v| v.to_string())
            .unwrap_or_default();
        let metrics = row.get("metrics");
        let seconds = metrics
            .and_then(|m| m.get("seconds"))
            .and_then(Value::as_f64);
        let cpu_avg = metrics
            .and_then(|m| m.get("average_cpus"))
            .and_then(Value::as_f64)
            .or_else(|| {
                let cpu_s = metrics
                    .and_then(|m| m.get("cpu_seconds"))
                    .and_then(Value::as_f64)?;
                let sec = seconds.filter(|s| *s > 0.0)?;
                Some(cpu_s / sec)
            });
        let ram_peak = metrics
            .and_then(|m| m.get("memory_peak_bytes"))
            .and_then(Value::as_f64)
            .map(|v| (v.round() as i64).to_string())
            .unwrap_or_default();
        let ram_avg = metrics
            .and_then(|m| m.get("memory_avg_bytes"))
            .and_then(Value::as_f64)
            .map(|v| (v.round() as i64).to_string())
            .unwrap_or_default();
        let disk_peak = metrics
            .and_then(|m| m.get("disk_peak_bytes"))
            .and_then(Value::as_f64)
            .map(|v| (v.round() as i64).to_string())
            .unwrap_or_default();
        let exit_status = match row.get("outcome").and_then(Value::as_str) {
            None | Some("passed") => "0",
            Some("stopped" | "cancelled") => "143",
            Some("host-unavailable") => "78",
            Some(_) => "1",
        };
        let line = format!(
            "{timestamp_ms},{},{ram_peak},{ram_avg},{disk_peak},{},{exit_status}",
            cpu_avg.map(|v| v.to_string()).unwrap_or_default(),
            seconds.map(|v| v.to_string()).unwrap_or_default(),
        );
        grouped
            .entry((machine, job.to_owned()))
            .or_default()
            .push(line);
    }
    for ((machine, job), lines) in grouped {
        let dir = runner_history_dir(&history_dir, &machine);
        std::fs::create_dir_all(&dir).unwrap();
        let mut content = format!("{}\n", sdscheduler_ipc::HISTORY_CSV_HEADER);
        for line in lines {
            content.push_str(&line);
            content.push('\n');
        }
        seeddesk_atomic_file::write(dir.join(format!("{job}.csv")), content).unwrap();
    }
}

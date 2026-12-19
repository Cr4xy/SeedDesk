//! Production algorithms under synthetic load. Run with scripts/performance.py.
//! These tests are deliberately ignored by every ordinary acceptance command.

use seeddesk_performance_support as support;

use seeddesk_core::{
    desktop_protocol::{scene_identity, SceneRect, SolidSceneElement},
    model::{Rect, SharedPointer},
    performance::{Counter, Phase, Recorder},
};
use std::{
    hint::black_box,
    io::{Read, Write},
    os::unix::net::UnixStream,
    time::Duration,
};
use support::{measure, scale};

fn scene() -> Vec<SolidSceneElement> {
    (0..2048 * scale())
        .map(|i| SolidSceneElement {
            rectangle: SceneRect::from_logical(Rect {
                x: (i % 1920) as i32,
                y: (i % 1080) as i32,
                width: 20,
                height: 2,
            }),
            rgba: [20, 40, 60, 255],
            pointer_opaque: false,
        })
        .collect()
}

#[test]
#[ignore = "opt-in performance workload"]
fn scene_hash() {
    let scene = scene();
    let expected = scene_identity(&scene);
    measure(
        || {
            let identity = scene_identity(black_box(&scene));
            assert_eq!(identity, expected);
            identity
        },
        scene.len(),
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn protocol_roundtrip() {
    let scene = scene();
    measure(
        || {
            let wire = serde_json::to_vec(black_box(&scene)).unwrap();
            let restored: Vec<SolidSceneElement> = serde_json::from_slice(&wire).unwrap();
            assert_eq!(restored.len(), scene.len());
            assert_eq!(restored.last(), scene.last());
            wire.len() as u64
        },
        scene.len(),
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn pointer_routing() {
    let outputs = (0..scale())
        .map(|i| Rect {
            x: (i as i32) * 1920,
            y: 0,
            width: 1920,
            height: 1080,
        })
        .collect();
    let pointer = SharedPointer::new(outputs);
    let width = 1920 * scale();
    let mut index = 0;
    measure(
        || {
            for _ in 0..1000 {
                index = (index + 719) % width;
                black_box(pointer.set_absolute(index as f64, 512.0));
            }
            assert_eq!(pointer.position().y, 512.0);
            index as u64
        },
        1000,
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn recorder_contention() {
    let recorder = Recorder::new();
    let workers = scale().min(16);
    measure(
        || {
            let barrier = std::sync::Barrier::new(workers);
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    let recorder = &recorder;
                    let barrier = &barrier;
                    scope.spawn(move || {
                        barrier.wait();
                        for _ in 0..1000 {
                            recorder.record(Phase::FrameRender, Duration::from_micros(10), None);
                            recorder.increment(Counter::FramesQueued);
                        }
                    });
                }
            });
            let report = recorder.take().report();
            assert_eq!(report.counters["frames_queued"], (workers * 1000) as u64);
            workers as u64
        },
        workers * 1000,
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn ipc_roundtrip() {
    let bytes = 4096 * scale();
    let (mut client, mut server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    client
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let thread = std::thread::spawn(move || {
        let mut buffer = vec![0; bytes];
        while server.read_exact(&mut buffer).is_ok() {
            if server.write_all(&buffer).is_err() {
                break;
            }
        }
    });
    let sent = vec![0x5a; bytes];
    let mut received = vec![0; bytes];
    measure(
        || {
            client.write_all(&sent).unwrap();
            client.read_exact(&mut received).unwrap();
            assert_eq!(received, sent);
            bytes as u64
        },
        bytes,
    );
    drop(client);
    thread.join().unwrap();
}

#[test]
#[ignore = "opt-in performance workload"]
fn capture_encode() {
    let side = 128 * scale().min(16);
    let pixels = (0..side * side * 4)
        .map(|i| (i % 251) as u8)
        .collect::<Vec<_>>();
    measure(
        || {
            let png = seeddesk_core::png::encode_rgba(side as u32, side as u32, black_box(&pixels))
                .unwrap();
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            png.len() as u64
        },
        side * side,
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn process_accounting() {
    use seeddesk_core::performance::{ProcessSampler, SessionMembership};
    let directory = tempfile::tempdir().unwrap();
    let count = 128 * scale();
    for index in 0..count {
        let pid = index + 100;
        let path = directory.path().join(pid.to_string());
        std::fs::create_dir(&path).unwrap();
        let parent = if index == 0 { 1 } else { 100 };
        seeddesk_atomic_file::write(
            path.join("stat"),
            format!(
                "{pid} (synthetic) S {parent} 100 0 0 -1 0 0 0 0 0 100 0 0 0 20 0 1 0 1234 0 20\n"
            ),
        )
        .unwrap();
    }
    let membership = SessionMembership {
        broker_pid: 100,
        ..SessionMembership::default()
    };
    let mut sampler = ProcessSampler::with_proc_root(directory.path().to_path_buf());
    measure(
        || {
            let (report, _) = sampler.sample(&membership, Duration::from_secs(1));
            assert_eq!(report.broker.processes, 1);
            assert_eq!(report.session_other.processes, count - 1);
            count as u64
        },
        count,
    );
}

// Measures the raw acquisition `HeldFlock` is built from, and ends every
// acquisition explicitly with `release_flock`, as `HeldFlock` does.
#[allow(clippy::disallowed_methods)]
#[test]
#[ignore = "opt-in performance workload"]
fn lock_contention() {
    use seeddesk_core::lock_diagnostics::{
        acquire_flock, publish_lock_context, release_flock, CrossProcessLockPurpose, LockAttempt,
        LockMode, LockProvenance,
    };
    let file = tempfile::NamedTempFile::new().unwrap();
    let workers = scale().min(16);
    measure(
        || {
            let barrier = std::sync::Barrier::new(workers);
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    let file = file.reopen().unwrap();
                    let barrier = &barrier;
                    scope.spawn(move || {
                        barrier.wait();
                        for _ in 0..16 {
                            let purpose = CrossProcessLockPurpose::MutatorSettingsWrite;
                            loop {
                                match acquire_flock(&file, LockMode::Exclusive, false, purpose)
                                    .unwrap()
                                {
                                    LockAttempt::Acquired => break,
                                    LockAttempt::Interrupted => continue,
                                    LockAttempt::Contended => {
                                        panic!("blocking lock returned contention")
                                    }
                                }
                            }
                            publish_lock_context(
                                &file,
                                purpose,
                                LockMode::Exclusive,
                                LockProvenance::ExclusiveAcquisition,
                            )
                            .unwrap();
                            release_flock(&file).unwrap();
                        }
                    });
                }
            });
            workers as u64
        },
        workers * 16,
    );
}

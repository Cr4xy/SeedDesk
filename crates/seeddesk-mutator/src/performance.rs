//! Synthetic transcript workloads, never provider requests or live chat data.

pub(crate) use seeddesk_performance_support as support;

use crate::{conversation, markdown};

fn layout(source: &str) -> usize {
    let metrics = markdown::Metrics {
        size: 16.0,
        advance: &|_, size| size / 2.0,
        code_advance: &|_, size| size * 0.6,
        line_box: &|size| ((size * 1.375) as i32, size as i32),
        fences: Default::default(),
        captions: Default::default(),
    };
    markdown::layout(source, markdown::Room::of(800), &metrics).len()
}

#[test]
#[ignore = "opt-in performance workload"]
fn markdown_layout() {
    let source = "# Synthetic message\nA **bold** answer with `code` and λ.\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n".repeat(32 * support::scale());
    support::measure(
        || {
            let count = layout(std::hint::black_box(&source));
            assert!(count > 0);
            count as u64
        },
        source.len(),
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn markdown_unmatched() {
    let source = "[synthetic ** [` unmatched _ punctuation ".repeat(256 * support::scale());
    support::measure(
        || {
            let count = layout(std::hint::black_box(&source));
            assert!(count > 0);
            count as u64
        },
        source.len(),
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn transcript_inlays() {
    let source = "Synthetic tool output, no attachment or widget marker. λ\n"
        .repeat(1024 * support::scale());
    support::measure(
        || {
            let sources = conversation::message_inlay_sources(std::hint::black_box(&source));
            assert!(sources.is_empty());
            source.len() as u64
        },
        source.len(),
    );
}

/// Models ~1.1 GiB window RSS (capped at 1 GiB) and a 32 MiB UI frame rewrite after a spawn: `fork`
/// write-protects private pages so the frame faults every page, whereas address-space-sharing spawn
/// avoids those COW faults.
fn contained_spawn_beside_a_frame(spawn: impl Fn()) {
    const MIB: usize = 1024 * 1024;
    const FRAME: usize = 32 * MIB;
    let length = 64 * MIB * support::scale().min(16);
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
    // SAFETY: a fresh private anonymous mapping, written only through
    // `write_every_page` and unmapped below.
    let memory = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            length,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(memory, libc::MAP_FAILED);
    // Ordinary pages, as a heap that never asked for huge ones has them.
    assert_eq!(
        unsafe { libc::madvise(memory, length, libc::MADV_NOHUGEPAGE) },
        0
    );
    let write_every_page = |bytes: usize, value: u8| {
        for offset in (0..bytes).step_by(page) {
            // SAFETY: within the mapping made above.
            unsafe { std::ptr::write_volatile(memory.cast::<u8>().add(offset), value) };
        }
    };
    let this_threads_minor_faults = || {
        let mut usage = unsafe { std::mem::zeroed::<libc::rusage>() };
        assert_eq!(
            unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut usage) },
            0
        );
        u64::try_from(usage.ru_minflt).unwrap()
    };
    write_every_page(length, 1);
    let operations = std::cell::Cell::new(0_u64);
    let frame_faults = std::cell::Cell::new(0_u64);
    support::measure(
        || {
            spawn();
            let before = this_threads_minor_faults();
            let round = operations.get();
            write_every_page(FRAME, (round % 251) as u8 + 2);
            frame_faults.set(frame_faults.get() + this_threads_minor_faults() - before);
            operations.set(round + 1);
            1
        },
        length / MIB,
    );
    println!(
        "contained spawn beside a {} MiB process: {:.0} faults rewriting the {} MiB frame after each spawn ({} pages)",
        length / MIB,
        frame_faults.get() as f64 / operations.get() as f64,
        FRAME / MIB,
        FRAME / page
    );
    // SAFETY: the mapping made above, no longer used.
    assert_eq!(unsafe { libc::munmap(memory, length) }, 0);
}

fn contained_true() -> std::process::Command {
    std::process::Command::new("/usr/bin/true")
}

#[test]
#[ignore = "opt-in performance workload"]
fn contained_spawn_beside_a_frame_fenced() {
    contained_spawn_beside_a_frame(|| {
        crate::run_quiet_command_with_timeout(
            &mut contained_true(),
            "spawn a contained command",
            std::time::Duration::from_secs(60),
        )
        .unwrap();
    });
}

/// The same contained command spawned through the pre-exec fence that
/// direct Bubblewrap starts keep, which forks.
#[test]
#[ignore = "opt-in performance workload"]
fn contained_spawn_beside_a_frame_forking() {
    use std::os::unix::process::CommandExt;
    contained_spawn_beside_a_frame(|| {
        let mut isolated = crate::isolated_auxiliary_command(&contained_true()).unwrap();
        isolated
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0);
        let mut child = crate::spawn_supervised_sandbox_child(&mut isolated).unwrap();
        assert!(crate::wait_observed_child(&mut child).unwrap().success());
    });
}

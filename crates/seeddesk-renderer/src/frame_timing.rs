//! How long each drawn frame of a display took, for that display's quality
//! ladder.
//!
//! Every output keeps its own [`OutputFrameClock`]: a [`QualityLadder`]
//! judging its frames against its own refresh, so a 60 Hz and a 144 Hz
//! display sharing the daemon neither mix their streaks nor reset each
//! other's budget, and a display whose refresh is unknown holds its level.
//!
//! On the zero-copy Vulkan path the frame-submit thread only encodes a
//! frame; the GPU draws it afterwards. A GPU-bound frame therefore takes
//! longer than its encoding shows, and the ladder reads the frame's real
//! completion from the kernel instead: the render-done `sync_file` the
//! frame exports carries the `CLOCK_MONOTONIC` time its fence signalled
//! ([`fence_state`]). The frame is resolved when its output submits its
//! next frame ([`gpu_frame_duration_us`]), measured from the later of the
//! frame's start and the moment its wait fences (the slot's release by
//! scanout and every client buffer's acquire) signalled: a slow client or
//! scanout is not drawing work the ladder could shed.

use std::collections::VecDeque;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::sync::{Arc, Mutex};

use seeddesk_core::renderer_protocol::CompletedGpuFrames;
use seeddesk_render::{QualityLadder, QualityLevel};

/// Computes the per-frame budget in microseconds from the output's real
/// millihertz refresh rate, or `None` while the refresh is unknown (`0`):
/// never an assumed 60 Hz.
#[must_use]
pub fn frame_budget_us_from_refresh_mhz(refresh_mhz: u32) -> Option<u64> {
    if refresh_mhz == 0 {
        return None;
    }
    Some((1_000_000_000u64 / u64::from(refresh_mhz)).max(1))
}

/// Frame durations a test hands the daemon in place of measuring them, one
/// per drawn frame, in microseconds. A drawn frame finding none queued is
/// not recorded. Clones share one queue.
#[derive(Clone, Debug, Default)]
pub struct ScriptedFrameTimes(Arc<Mutex<VecDeque<u64>>>);

impl ScriptedFrameTimes {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&self, duration_us: u64) {
        self.queue().push_back(duration_us);
    }

    pub fn len(&self) -> usize {
        self.queue().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn next(&self) -> Option<u64> {
        self.queue().pop_front()
    }

    fn queue(&self) -> std::sync::MutexGuard<'_, VecDeque<u64>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FenceState {
    /// Signalled at this `CLOCK_MONOTONIC` time, in nanoseconds.
    Signaled {
        at_ns: u64,
    },
    Pending,
    /// The file says nothing usable: it is no `sync_file`, the query
    /// failed, the fence failed, or it signalled without a timestamp.
    Unknown,
}

/// `struct sync_file_info` of `linux/sync_file.h`.
#[repr(C)]
#[derive(Clone, Copy)]
struct SyncFileInfo {
    name: [u8; 32],
    status: i32,
    flags: u32,
    num_fences: u32,
    pad: u32,
    sync_fence_info: u64,
}

/// `struct sync_fence_info` of `linux/sync_file.h`.
#[repr(C)]
#[derive(Clone, Copy)]
struct SyncFenceInfo {
    obj_name: [u8; 32],
    driver_name: [u8; 32],
    status: i32,
    flags: u32,
    timestamp_ns: u64,
}

/// `SYNC_IOC_FILE_INFO`: `_IOWR('>', 4, struct sync_file_info)`.
const SYNC_IOC_FILE_INFO: u64 =
    (3 << 30) | ((std::mem::size_of::<SyncFileInfo>() as u64) << 16) | ((b'>' as u64) << 8) | 4;

/// The most fences one merged `sync_file` is read for.
const MAX_FENCES_READ: u32 = 64;

/// Reads `fd`'s `sync_file`: whether its fences all signalled, and when the
/// last of them did. Never blocks.
pub fn fence_state(fd: BorrowedFd<'_>) -> FenceState {
    let zeroed_file = SyncFileInfo {
        name: [0; 32],
        status: 0,
        flags: 0,
        num_fences: 0,
        pad: 0,
        sync_fence_info: 0,
    };
    let mut info = zeroed_file;
    // SAFETY: `info` is a live `sync_file_info` the kernel fills in; with
    // `num_fences` zero it writes no fence array.
    let counted = unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            SYNC_IOC_FILE_INFO as _,
            std::ptr::addr_of_mut!(info),
        )
    };
    if counted != 0 {
        return FenceState::Unknown;
    }
    match info.status {
        0 => return FenceState::Pending,
        1 => {}
        _ => return FenceState::Unknown,
    }
    let count = info.num_fences;
    if count == 0 || count > MAX_FENCES_READ {
        return FenceState::Unknown;
    }
    let mut fences = vec![
        SyncFenceInfo {
            obj_name: [0; 32],
            driver_name: [0; 32],
            status: 0,
            flags: 0,
            timestamp_ns: 0,
        };
        count as usize
    ];
    let mut info = SyncFileInfo {
        num_fences: count,
        sync_fence_info: fences.as_mut_ptr() as u64,
        ..zeroed_file
    };
    // SAFETY: `fences` holds `count` writable `sync_fence_info`s and stays
    // alive across the call; the kernel writes at most `num_fences` of them.
    let read = unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            SYNC_IOC_FILE_INFO as _,
            std::ptr::addr_of_mut!(info),
        )
    };
    if read != 0 || info.status != 1 {
        return FenceState::Unknown;
    }
    let mut last = 0;
    for fence in &fences[..(info.num_fences.min(count) as usize)] {
        if fence.status != 1 || fence.timestamp_ns == 0 {
            return FenceState::Unknown;
        }
        last = last.max(fence.timestamp_ns);
    }
    FenceState::Signaled { at_ns: last }
}

/// Returns GPU frame duration in us from start_ns (GPU waits on nothing since the broker hands over
/// no in-flight buffer): uses done timestamp if signaled, now_ns lower bound if pending, or cpu_us
/// encoding time if unreadable.
pub fn gpu_frame_duration_us(start_ns: u64, cpu_us: u64, done: FenceState, now_ns: u64) -> u64 {
    let gpu_us = match done {
        FenceState::Signaled { at_ns } => at_ns.saturating_sub(start_ns) / 1_000,
        FenceState::Pending => now_ns.saturating_sub(start_ns) / 1_000,
        FenceState::Unknown => 0,
    };
    cpu_us.max(gpu_us)
}

/// A frame the GPU may still be drawing, kept until its output's next frame.
#[derive(Debug)]
pub struct PendingGpuFrame {
    /// When the frame started, on `CLOCK_MONOTONIC`.
    pub start_ns: u64,
    pub cpu_us: u64,
    /// Just before it was submitted to the GPU, on `CLOCK_MONOTONIC`.
    pub submitted_ns: u64,
    /// A copy of its render-done fence.
    pub done: OwnedFd,
}

#[derive(Debug)]
pub struct OutputFrameClock {
    ladder: QualityLadder,
    pending_gpu: Option<PendingGpuFrame>,
    /// Frames whose fence had not signalled when the ladder judged them, oldest
    /// first, kept so the GPU time reported leaves out none of the slow ones.
    late: VecDeque<PendingGpuFrame>,
    completed: CompletedGpuFrames,
}

/// How many frames may wait for a late fence. Past it the oldest goes unreported.
const MAX_LATE_FRAMES: usize = 4;

impl OutputFrameClock {
    pub fn new(refresh_mhz: u32, level: QualityLevel) -> Self {
        Self {
            ladder: QualityLadder::with_budget(
                level,
                frame_budget_us_from_refresh_mhz(refresh_mhz),
            ),
            pending_gpu: None,
            late: VecDeque::new(),
            completed: CompletedGpuFrames::default(),
        }
    }

    /// Judges the frames from now on against `refresh_mhz`, keeping the
    /// level reached (a modeset to another rate restarts only the streaks).
    pub fn set_refresh_mhz(&mut self, refresh_mhz: u32) {
        self.ladder
            .set_target_frame_budget_us(frame_budget_us_from_refresh_mhz(refresh_mhz));
        self.pending_gpu = None;
        self.late.clear();
    }

    pub fn level(&self) -> QualityLevel {
        self.ladder.level()
    }

    pub fn ladder(&self) -> &QualityLadder {
        &self.ladder
    }

    pub fn ladder_mut(&mut self) -> &mut QualityLadder {
        &mut self.ladder
    }

    pub fn record(&mut self, duration_us: u64) -> QualityLevel {
        self.ladder.record_frame_us(duration_us)
    }

    /// Keeps a frame the GPU draws after this call until it can be timed,
    /// first timing the previous one ([`Self::resolve_pending`]).
    pub fn defer_gpu_frame(
        &mut self,
        frame: PendingGpuFrame,
        fence: impl Fn(BorrowedFd<'_>) -> FenceState,
        now_ns: u64,
    ) {
        self.resolve_pending(fence, now_ns);
        self.pending_gpu = Some(frame);
    }

    pub fn resolve_pending(
        &mut self,
        fence: impl Fn(BorrowedFd<'_>) -> FenceState,
        now_ns: u64,
    ) -> Option<u64> {
        self.collect_late(&fence);
        let frame = self.pending_gpu.take()?;
        let done = fence(frame.done.as_fd());
        let duration = gpu_frame_duration_us(frame.start_ns, frame.cpu_us, done, now_ns);
        self.record(duration);
        match done {
            FenceState::Signaled { at_ns } => self
                .completed
                .add(at_ns.saturating_sub(frame.submitted_ns) / 1_000),
            FenceState::Pending => {
                if self.late.len() == MAX_LATE_FRAMES {
                    self.late.pop_front();
                }
                self.late.push_back(frame);
            }
            FenceState::Unknown => {}
        }
        Some(duration)
    }

    fn collect_late(&mut self, fence: &impl Fn(BorrowedFd<'_>) -> FenceState) {
        while let Some(frame) = self.late.front() {
            match fence(frame.done.as_fd()) {
                FenceState::Pending => break,
                FenceState::Signaled { at_ns } => self
                    .completed
                    .add(at_ns.saturating_sub(frame.submitted_ns) / 1_000),
                FenceState::Unknown => {}
            }
            self.late.pop_front();
        }
    }

    pub fn take_completed_gpu(&mut self) -> Option<CompletedGpuFrames> {
        let completed = std::mem::take(&mut self.completed);
        (completed.frames > 0).then_some(completed)
    }

    pub fn has_pending_gpu_frame(&self) -> bool {
        self.pending_gpu.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_refresh_has_no_budget_and_never_pretends_to_be_60_hz() {
        assert_eq!(frame_budget_us_from_refresh_mhz(0), None);
        assert_eq!(frame_budget_us_from_refresh_mhz(144_000), Some(6_944));
        assert_eq!(frame_budget_us_from_refresh_mhz(60_000), Some(16_666));
        let mut clock = OutputFrameClock::new(0, QualityLevel::High);
        for _ in 0..10 {
            clock.record(1_000_000);
        }
        assert_eq!(clock.level(), QualityLevel::High);
        assert_eq!(clock.ladder().target_frame_budget_us(), None);
    }

    #[test]
    fn a_gpu_frame_counts_from_its_start_to_its_render_done_fence() {
        let start = 1_000_000_000;
        let signaled = |at_ns| FenceState::Signaled { at_ns };
        // Encoded in 1 ms, drawn by the GPU until 9 ms in: a 144 Hz overrun
        // the encoding alone would never show.
        assert_eq!(
            gpu_frame_duration_us(start, 1_000, signaled(start + 9_000_000), start),
            9_000
        );
        // Still drawing when the output's next frame comes: at least that long.
        assert_eq!(
            gpu_frame_duration_us(start, 1_000, FenceState::Pending, start + 8_000_000),
            8_000
        );
        // An unreadable render-done fence leaves the encoding time; the
        // encoding is never undercut by an early fence.
        assert_eq!(
            gpu_frame_duration_us(start, 1_000, FenceState::Unknown, start),
            1_000
        );
        assert_eq!(
            gpu_frame_duration_us(start, 3_000, signaled(start + 500_000), start),
            3_000
        );
    }

    /// A stand-in fence: any file, read through a table of what each says.
    fn stand_in() -> OwnedFd {
        let (read, _write) = std::io::pipe().unwrap();
        read.into()
    }

    #[test]
    fn a_gpu_bound_output_steps_down_by_its_render_done_fences() {
        let mut clock = OutputFrameClock::new(144_000, QualityLevel::High);
        let mut now = 10_000_000_000u64;
        let interval = 6_944_444;
        let mut previous_start = None;
        for frame in 0..QualityLadder::DEFAULT_STEP_DOWN_FRAMES + 1 {
            let done = stand_in();
            let done_raw = done.as_raw_fd();
            let pending = PendingGpuFrame {
                start_ns: now,
                cpu_us: 900,
                submitted_ns: now + 900_000,
                done,
            };
            // The previous frame, read as this one is handed over,
            // signalled 8 ms after it started.
            let resolved_start = previous_start.replace(now);
            now += interval;
            clock.defer_gpu_frame(
                pending,
                |fd| {
                    assert_ne!(fd.as_raw_fd(), done_raw, "only the previous frame is read");
                    FenceState::Signaled {
                        at_ns: resolved_start.expect("a previous frame") + 8_000_000,
                    }
                },
                now,
            );
            let expected = if frame < QualityLadder::DEFAULT_STEP_DOWN_FRAMES {
                QualityLevel::High
            } else {
                QualityLevel::Medium
            };
            assert_eq!(clock.level(), expected, "after frame {frame}");
        }
        assert!(clock.has_pending_gpu_frame());
        assert_eq!(clock.ladder().rolling_average_us(), 8_000);
        assert_eq!(clock.ladder().target_frame_budget_us(), Some(6_944));
    }

    /// GPU time runs from submission, apart from the encoding before it, and
    /// a frame still drawing when the ladder judges it is reported later at
    /// its real length rather than dropped.
    #[test]
    fn completed_gpu_time_starts_at_submission_and_keeps_late_frames() {
        let mut clock = OutputFrameClock::new(144_000, QualityLevel::High);
        let pending = |start_ns: u64, submitted_ns| PendingGpuFrame {
            start_ns,
            cpu_us: 4_000,
            submitted_ns,
            done: stand_in(),
        };
        assert_eq!(clock.take_completed_gpu(), None);
        clock.defer_gpu_frame(pending(0, 4_000_000), |_| FenceState::Unknown, 0);
        clock.resolve_pending(|_| FenceState::Signaled { at_ns: 6_000_000 }, 7_000_000);
        let one = CompletedGpuFrames {
            frames: 1,
            total_us: 2_000,
            max_us: 2_000,
        };
        assert_eq!(clock.take_completed_gpu(), Some(one));
        assert_eq!(clock.take_completed_gpu(), None, "reported once");

        clock.defer_gpu_frame(pending(10_000_000, 14_000_000), |_| FenceState::Unknown, 0);
        clock.resolve_pending(|_| FenceState::Pending, 17_000_000);
        assert_eq!(clock.take_completed_gpu(), None);
        // The next look finds it took 12 ms, and an unreadable fence says
        // nothing about its frame.
        clock.defer_gpu_frame(pending(17_000_000, 18_000_000), |_| FenceState::Pending, 0);
        let first = std::cell::Cell::new(true);
        clock.resolve_pending(
            |_| {
                if first.replace(false) {
                    FenceState::Signaled { at_ns: 26_000_000 }
                } else {
                    FenceState::Unknown
                }
            },
            24_000_000,
        );
        assert_eq!(
            clock.take_completed_gpu(),
            Some(CompletedGpuFrames {
                frames: 1,
                total_us: 12_000,
                max_us: 12_000,
            })
        );
    }

    #[test]
    fn late_frames_are_bounded_and_a_modeset_forgets_them() {
        let mut clock = OutputFrameClock::new(60_000, QualityLevel::High);
        for index in 0..MAX_LATE_FRAMES as u64 + 3 {
            clock.defer_gpu_frame(
                PendingGpuFrame {
                    start_ns: index,
                    cpu_us: 1,
                    submitted_ns: index,
                    done: stand_in(),
                },
                |_| FenceState::Pending,
                index,
            );
        }
        clock.resolve_pending(|_| FenceState::Pending, 99);
        assert_eq!(clock.late.len(), MAX_LATE_FRAMES);
        clock.set_refresh_mhz(144_000);
        assert!(clock.late.is_empty());
        clock.resolve_pending(|_| FenceState::Signaled { at_ns: 100 }, 100);
        assert_eq!(clock.take_completed_gpu(), None);
    }

    #[test]
    fn a_file_that_is_no_sync_file_reads_as_unknown() {
        let file = stand_in();
        assert_eq!(fence_state(file.as_fd()), FenceState::Unknown);
    }

    #[test]
    fn scripted_frame_times_are_handed_out_in_order_once() {
        let script = ScriptedFrameTimes::new();
        let shared = script.clone();
        script.push(5);
        script.push(7);
        assert_eq!(shared.len(), 2);
        assert_eq!(shared.next(), Some(5));
        assert_eq!(script.next(), Some(7));
        assert_eq!(script.next(), None);
        assert!(shared.is_empty());
    }
}

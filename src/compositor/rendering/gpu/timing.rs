//! What the GPU itself spends on each pass of a frame, measured by the
//! renderer's own timer queries.
//!
//! Every CPU-side phase says how long the broker spent *asking* for a frame.
//! On a renderer that advertises a timestamp query, these say how long the
//! GPU spent carrying it out, which is the part of `frame_finish` and of an
//! unfenced `frame_paint` the CPU can only wait for.
//!
//! The one rule this module keeps is that measuring never makes a frame wait:
//! a timestamp is only ever *asked* for while the frame is drawn, and its
//! result is read on a later frame, once the driver says it is available.
//! Nothing here calls `glFinish` or reads a query that has not completed. A
//! device whose driver keeps results back for longer than a few frames loses
//! timings rather than holding frames for them.
//!
//! A frame's draws are timed as runs of one [`GpuPass`]: the first draw of a
//! pass after a draw of another starts a run, and every following draw of the
//! same pass moves the run's end. A pass timed while another is open — the
//! shell art a backdrop blur composes, say — belongs to the open pass.

use super::*;
use crate::performance::GpuPass;
use smithay::backend::renderer::gles::ffi;
use std::{cell::RefCell, collections::VecDeque, ffi::CStr, rc::Rc};

/// `GL_TIMESTAMP_EXT`, which `GL_TIMESTAMP` shares.
const TIMESTAMP: u32 = 0x8E28;
/// `GL_QUERY_COUNTER_BITS_EXT`.
const QUERY_COUNTER_BITS: u32 = 0x8864;
/// `GL_QUERY_RESULT_EXT`.
const QUERY_RESULT: u32 = 0x8866;
/// `GL_QUERY_RESULT_AVAILABLE_EXT`.
const QUERY_RESULT_AVAILABLE: u32 = 0x8867;
/// `GL_GPU_DISJOINT_EXT`.
const GPU_DISJOINT: u32 = 0x8FBB;

/// The most frames whose timings may wait to be read. A driver that holds
/// results back longer costs the frames after it their timings, never a wait.
const MAX_PENDING_FRAMES: usize = 4;
/// The most pass runs timed in one frame. Past it, a draw is timed only
/// when it continues the frame's last run; the rest go untimed.
const MAX_RUNS_PER_FRAME: usize = 64;
/// Every query one device may hold: two per run of every frame that can be
/// waiting, and the frame being drawn.
const MAX_QUERIES: usize = 2 * MAX_RUNS_PER_FRAME * (MAX_PENDING_FRAMES + 1);

type GenQueries = unsafe extern "system" fn(i32, *mut u32);
type GetQueryiv = unsafe extern "system" fn(u32, u32, *mut i32);
type QueryCounter = unsafe extern "system" fn(u32, u32);
type GetQueryObjectuiv = unsafe extern "system" fn(u32, u32, *mut u32);
type GetQueryObjectui64v = unsafe extern "system" fn(u32, u32, *mut u64);

#[derive(Clone, Copy)]
struct TimerQueries {
    generate: GenQueries,
    counter: QueryCounter,
    available: GetQueryObjectuiv,
    result: GetQueryObjectui64v,
    /// Whether the driver reports a disjoint operation, which only
    /// `GL_EXT_disjoint_timer_query` does.
    disjoint: bool,
}

impl TimerQueries {
    /// Probes the current context for timestamp queries (`GL_EXT_disjoint_timer_query` on GLES or
    /// `GL_ARB_timer_query` on desktop GL). Rejects `GL_EXT_timer_query` (elapsed-only, no
    /// timestamps) and 0-bit counters.
    fn probe(gl: &ffi::Gles2) -> Option<Self> {
        // SAFETY: the renderer made its context current for this call, and
        // an extension string the driver returns is NUL-terminated.
        let extensions = unsafe {
            let extensions = gl.GetString(ffi::EXTENSIONS);
            if extensions.is_null() {
                return None;
            }
            CStr::from_ptr(extensions.cast())
                .to_string_lossy()
                .into_owned()
        };
        let advertised = |name: &str| extensions.split_ascii_whitespace().any(|ext| ext == name);
        let (suffix, disjoint) = if advertised("GL_EXT_disjoint_timer_query") {
            ("EXT", true)
        } else if advertised("GL_ARB_timer_query") {
            ("", false)
        } else {
            return None;
        };
        // SAFETY: the context is current, and every pointer is checked
        // before it is turned into the function type its extension declares.
        unsafe {
            let load = |name: &str| {
                let address = smithay::backend::egl::get_proc_address(&format!("gl{name}{suffix}"));
                (!address.is_null()).then_some(address)
            };
            let generate = load("GenQueries")?;
            let parameter = load("GetQueryiv")?;
            let counter = load("QueryCounter")?;
            let available = load("GetQueryObjectuiv")?;
            let result = load("GetQueryObjectui64v")?;
            let parameter = std::mem::transmute::<*const std::ffi::c_void, GetQueryiv>(parameter);
            let mut bits = 0;
            parameter(TIMESTAMP, QUERY_COUNTER_BITS, &mut bits);
            if bits <= 0 {
                return None;
            }
            Some(Self {
                generate: std::mem::transmute::<*const std::ffi::c_void, GenQueries>(generate),
                counter: std::mem::transmute::<*const std::ffi::c_void, QueryCounter>(counter),
                available: std::mem::transmute::<*const std::ffi::c_void, GetQueryObjectuiv>(
                    available,
                ),
                result: std::mem::transmute::<*const std::ffi::c_void, GetQueryObjectui64v>(result),
                disjoint,
            })
        }
    }
}

/// One run of a pass: the timestamp asked for before its first draw and the
/// one asked for after its last.
struct Run {
    pass: GpuPass,
    start: u32,
    end: u32,
}

struct TimedFrame {
    /// The display the frame was painted for, whose `.gpu` tally it adds to;
    /// a capture stream's frame has none.
    output: Option<String>,
    /// The pass everything the frame draws belongs to, when that is decided
    /// by what the frame is rather than what it draws.
    forced: Option<GpuPass>,
    runs: Vec<Run>,
}

#[derive(Default)]
pub(in crate::compositor) struct GpuTimer {
    queries: Option<TimerQueries>,
    allocated: usize,
    free: Vec<u32>,
    pending: VecDeque<TimedFrame>,
    current: Option<TimedFrame>,
    /// How many timed passes are open, so a pass inside another belongs to it.
    depth: u32,
}

pub(in crate::compositor) type SharedGpuTimer = Rc<RefCell<GpuTimer>>;

thread_local! {
    static ACTIVE: RefCell<Option<SharedGpuTimer>> = const { RefCell::new(None) };
}

impl GpuTimer {
    pub(in crate::compositor) fn probe(renderer: &mut GlesRenderer) -> SharedGpuTimer {
        let queries = renderer.with_context(TimerQueries::probe).ok().flatten();
        Rc::new(RefCell::new(Self {
            queries,
            ..Self::default()
        }))
    }

    pub(in crate::compositor) fn available(&self) -> bool {
        self.queries.is_some()
    }

    fn query(&mut self, queries: TimerQueries) -> Option<u32> {
        if let Some(query) = self.free.pop() {
            return Some(query);
        }
        if self.allocated >= MAX_QUERIES {
            return None;
        }
        let mut query = 0;
        // SAFETY: the frame being drawn holds the context current.
        unsafe { (queries.generate)(1, &mut query) };
        (query != 0).then(|| {
            self.allocated += 1;
            query
        })
    }

    /// Starts or extends a `pass` run; returns false (no-op) when unsupported, no frame is active,
    /// another pass is open, or run/query limits are reached.
    fn open(&mut self, pass: GpuPass) -> bool {
        let Some(queries) = self.queries else {
            return false;
        };
        if self.depth > 0 || self.current.is_none() {
            return false;
        }
        let frame = self.current.as_mut().expect("checked above");
        let pass = frame.forced.unwrap_or(pass);
        if frame.runs.last().is_some_and(|run| run.pass == pass) {
            self.depth += 1;
            return true;
        }
        if frame.runs.len() >= MAX_RUNS_PER_FRAME {
            return false;
        }
        let Some(start) = self.query(queries) else {
            return false;
        };
        let Some(end) = self.query(queries) else {
            self.free.push(start);
            return false;
        };
        // SAFETY: the frame being drawn holds the context current.
        unsafe { (queries.counter)(start, TIMESTAMP) };
        let frame = self.current.as_mut().expect("checked above");
        frame.runs.push(Run { pass, start, end });
        self.depth += 1;
        true
    }

    /// Ends the open pass, moving its run's end to now.
    fn close(&mut self) {
        self.depth = self.depth.saturating_sub(1);
        let (Some(queries), Some(frame)) = (self.queries, self.current.as_ref()) else {
            return;
        };
        if let Some(run) = frame.runs.last() {
            // Asking an issued query again replaces its result, which is what
            // lets one run stand for any number of draws.
            // SAFETY: the frame being drawn holds the context current.
            unsafe { (queries.counter)(run.end, TIMESTAMP) };
        }
    }

    /// Records every waiting frame whose timestamps have all arrived, oldest
    /// first, and stops at the first that has not: nothing here waits.
    fn collect(&mut self, gl: &ffi::Gles2) {
        let Some(queries) = self.queries else {
            return;
        };
        let ready = |query: u32| {
            let mut available = 0;
            // SAFETY: the renderer made its context current for this call,
            // and every query read here was issued on it.
            unsafe { (queries.available)(query, QUERY_RESULT_AVAILABLE, &mut available) };
            available != 0
        };
        let complete = self
            .pending
            .iter()
            .take_while(|frame| {
                frame
                    .runs
                    .iter()
                    .all(|run| ready(run.start) && ready(run.end))
            })
            .count();
        if queries.disjoint {
            let mut disjoint = 0;
            // SAFETY: the context is current; reading the flag clears it.
            unsafe { gl.GetIntegerv(GPU_DISJOINT, &mut disjoint) };
            if disjoint != 0 {
                // Any timing still on the GPU may span the disjoint
                // operation, so none of them is published.
                performance::recorder().increment(Counter::GpuTimingsDisjoint);
                for frame in std::mem::take(&mut self.pending) {
                    self.recycle(frame);
                }
                return;
            }
        }
        let recorder = performance::recorder();
        for _ in 0..complete {
            let frame = self.pending.pop_front().expect("counted above");
            let mut total = 0_u64;
            for run in &frame.runs {
                let (mut start, mut end) = (0, 0);
                // SAFETY: the context is current and both results are
                // available, so neither read waits.
                unsafe {
                    (queries.result)(run.start, QUERY_RESULT, &mut start);
                    (queries.result)(run.end, QUERY_RESULT, &mut end);
                }
                let spent = end.saturating_sub(start);
                total = total.saturating_add(spent);
                recorder.record_gpu_pass(run.pass, Duration::from_nanos(spent));
            }
            if let Some(output) = &frame.output {
                recorder.record_output_gpu(output, Duration::from_nanos(total));
            }
            self.recycle(frame);
        }
    }

    fn recycle(&mut self, frame: TimedFrame) {
        for run in frame.runs {
            self.free.extend([run.start, run.end]);
        }
    }
}

/// Times one frame on its device for as long as it lives. A frame that draws
/// nothing timed, and one whose device cannot time it, leaves nothing behind.
pub(in crate::compositor) struct GpuTimingScope {
    timer: Option<SharedGpuTimer>,
    previous: Option<SharedGpuTimer>,
}

impl GpuTimingScope {
    pub(in crate::compositor) fn frame(timer: &SharedGpuTimer, output: &str) -> Self {
        Self::enter(timer, Some(output.to_owned()), None)
    }

    pub(in crate::compositor) fn capture(timer: &SharedGpuTimer) -> Self {
        Self::enter(timer, None, Some(GpuPass::Capture))
    }

    fn enter(timer: &SharedGpuTimer, output: Option<String>, forced: Option<GpuPass>) -> Self {
        let inert = Self {
            timer: None,
            previous: None,
        };
        {
            let mut held = timer.borrow_mut();
            if !held.available() {
                if output.is_some() {
                    performance::recorder().increment(Counter::GpuTimingsUnavailable);
                }
                return inert;
            }
            // A frame inside another is timed as part of it, and one that
            // would wait behind too many others is not timed at all.
            if held.current.is_some() || held.pending.len() >= MAX_PENDING_FRAMES {
                return inert;
            }
            held.current = Some(TimedFrame {
                output,
                forced,
                runs: Vec::new(),
            });
            held.depth = 0;
        }
        let previous = ACTIVE.with(|active| active.replace(Some(Rc::clone(timer))));
        Self {
            timer: Some(Rc::clone(timer)),
            previous,
        }
    }
}

impl Drop for GpuTimingScope {
    fn drop(&mut self) {
        let Some(timer) = self.timer.take() else {
            return;
        };
        let previous = self.previous.take();
        ACTIVE.with(|active| *active.borrow_mut() = previous);
        let mut held = timer.borrow_mut();
        held.depth = 0;
        if let Some(frame) = held.current.take() {
            if frame.runs.is_empty() {
                return;
            }
            held.pending.push_back(frame);
        }
    }
}

pub(in crate::compositor) fn collect_gpu_timings(
    renderer: &mut GlesRenderer,
    timer: &SharedGpuTimer,
) {
    if !timer.borrow().available() {
        return;
    }
    let _ = renderer.with_context(|gl| timer.borrow_mut().collect(gl));
}

pub(in crate::compositor) fn timed<R>(pass: GpuPass, work: impl FnOnce() -> R) -> R {
    let Some(timer) = ACTIVE.with(|active| active.borrow().clone()) else {
        return work();
    };
    let opened = timer.borrow_mut().open(pass);
    let result = work();
    if opened {
        timer.borrow_mut().close();
    }
    result
}

/// Times non-draw frame work (such as blur composition) as `pass`, making `renderer`'s GL context
/// current for timestamp queries.
pub(in crate::compositor) fn timed_on<R>(
    renderer: &mut GlesRenderer,
    pass: GpuPass,
    work: impl FnOnce(&mut GlesRenderer) -> R,
) -> R {
    if ACTIVE.with(|active| active.borrow().is_none()) || renderer.with_context(|_| ()).is_err() {
        return work(renderer);
    }
    timed(pass, || work(renderer))
}

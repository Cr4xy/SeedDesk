//! One latest-request executor for analysis, fitting and prepared plot scenes.
//! Slots are held only for transfers. No numerical work holds their lock,
//! and dropping the window cancels and wakes without joining its thread.
use crate::analysis::Analysis;
use crate::camera::Shown;
use crate::eval::Angle;
use crate::expr::{Answer, Definition};
use crate::plot;
use seeddesk_app_widgets::zoom_pan::Placed;
use seeddesk_app_window::shell::calloop::ping::Ping;
#[cfg(not(test))]
use seeddesk_wait::Forever;
use seeddesk_wait::Shared;
use std::cell::RefCell;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    Arc,
};

#[derive(Clone)]
pub struct Context {
    generation: Arc<AtomicU64>,
    expected: u64,
    shutdown: Arc<AtomicBool>,
    checkpoints: Option<Arc<AtomicUsize>>,
}
#[derive(Debug)]
pub struct Cancelled;
thread_local! { static CONTEXT: RefCell<Option<Context>> = const { RefCell::new(None) }; }
impl Context {
    pub fn checkpoint(&self) {
        if self.generation.load(Ordering::Acquire) != self.expected
            || self.shutdown.load(Ordering::Acquire)
            || self.checkpoints.as_ref().is_some_and(|remaining| {
                let mut value = remaining.load(Ordering::Relaxed);
                loop {
                    let Some(next) = value.checked_sub(1) else {
                        break true;
                    };
                    match remaining.compare_exchange_weak(
                        value,
                        next,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => break false,
                        Err(current) => value = current,
                    }
                }
            })
        {
            std::panic::resume_unwind(Box::new(Cancelled));
        }
    }
    fn within<R>(&self, work: impl FnOnce() -> R) -> R {
        struct Restore(Option<Context>);
        impl Drop for Restore {
            fn drop(&mut self) {
                CONTEXT.with(|slot| *slot.borrow_mut() = self.0.take());
            }
        }
        let _restore = Restore(CONTEXT.with(|slot| slot.replace(Some(self.clone()))));
        self.checkpoint();
        work()
    }
}
pub fn checkpoint() {
    CONTEXT.with(|slot| {
        if let Some(context) = slot.borrow().as_ref() {
            context.checkpoint();
        }
    });
}
/// Carry the explicit job context through a deep-stack continuation too.
pub fn grow<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    seeddesk_app_storage::guarded_stack::grow_with(work, || {
        let context = CONTEXT.with(|slot| slot.borrow().clone());
        move |work| match context {
            Some(context) => context.within(work),
            None => work(),
        }
    })
}

#[cfg(test)]
pub fn with_checkpoints<R>(permits: usize, work: impl FnOnce() -> R) -> R {
    Context {
        generation: Arc::new(AtomicU64::new(1)),
        expected: 1,
        shutdown: Arc::new(AtomicBool::new(false)),
        checkpoints: Some(Arc::new(AtomicUsize::new(permits))),
    }
    .within(work)
}

pub enum Job {
    Analyse {
        revision: u64,
        view_revision: u64,
        input: Arc<str>,
        answer: Option<Answer>,
        angle: Angle,
        definitions: Arc<Vec<Definition>>,
    },
    Fit {
        revision: u64,
        view_revision: u64,
        analysis: Arc<Analysis>,
    },
    Plot {
        analysis: Arc<Analysis>,
        placed: Placed,
        serial: u64,
        scale: i32,
        on_card: bool,
        pointer: Option<(i32, i32)>,
        probe: Option<[u64; 2]>,
        /// How much of its time every flow in the line is run for.
        along: f64,
    },
}
pub enum Result {
    Analysis {
        revision: u64,
        view_revision: u64,
        analysis: Arc<Analysis>,
        fit: Option<Shown>,
        definitions: Arc<Vec<Definition>>,
        programs: [Option<Arc<crate::shader::Program>>; 2],
    },
    Fit {
        revision: u64,
        view_revision: u64,
        fit: Option<Shown>,
    },
    Plot(Arc<plot::Scene>),
    Failed(crate::locale::Error),
}
struct Request {
    job: Job,
    context: Context,
    /// Holds a footage recording's frame until the loop takes this job's
    /// result in, or the job is put down (`seeddesk_app_window::footage`).
    hold: seeddesk_app_window::footage::Hold,
}
#[cfg(test)]
pub struct Ticket(Request);
enum Retired {
    Analysis(Arc<Analysis>),
    Definitions(Arc<Vec<Definition>>),
    Reply(Result),
}
impl Retired {
    fn dispose(self) {
        match self {
            Self::Analysis(value) => drop(value),
            Self::Definitions(value) => drop(value),
            Self::Reply(value) => drop(value),
        }
    }
}
struct Slots {
    pending: Option<Request>,
    result: Option<Result>,
    /// The published result's footage hold, ended when the loop takes it.
    held: Option<seeddesk_app_window::footage::Hold>,
    closed: bool,
    retired: Vec<Retired>,
    /// Newer work replaced older: a plot's search left waiting between
    /// slices for the older is to be put down. Many replacements before the
    /// worker looks are one.
    retire_search: bool,
}
pub struct Executor {
    slots: Arc<Shared<Slots>>,
    generation: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
    failure: Option<crate::locale::Error>,
    #[cfg(test)]
    manual: bool,
    #[cfg(test)]
    backdrop: RefCell<plot::Backdrop>,
}
impl Executor {
    pub fn new(wake: Option<Ping>) -> Self {
        let slots = Arc::new(Shared::new(Slots {
            pending: None,
            result: None,
            held: None,
            closed: false,
            retired: Vec::new(),
            retire_search: false,
        }));
        let generation = Arc::new(AtomicU64::new(0));
        let shutdown = Arc::new(AtomicBool::new(false));
        #[cfg(test)]
        {
            let _ = wake;
            Self {
                slots,
                generation,
                shutdown,
                failure: None,
                manual: true,
                backdrop: RefCell::new(plot::Backdrop::default()),
            }
        }
        #[cfg(not(test))]
        {
            let worker_slots = Arc::clone(&slots);
            let current = Arc::clone(&generation);
            let failure = std::thread::Builder::new()
                .name("calculator-work".to_owned())
                .spawn(move || {
                    let mut backdrop = plot::Backdrop::default();
                    loop {
                        let (request, retired, retire_search) = {
                            let mut slot = worker_slots
                                .wait_until(&Forever, |slot| {
                                    slot.closed
                                        || slot.pending.is_some()
                                        || !slot.retired.is_empty()
                                        || slot.retire_search
                                })
                                .expect("unbounded job wait");
                            let retired = std::mem::take(&mut slot.retired);
                            let retire_search = std::mem::take(&mut slot.retire_search);
                            let request = if slot.closed {
                                None
                            } else {
                                slot.pending.take()
                            };
                            (request, retired, retire_search)
                        };
                        for old in retired {
                            old.dispose();
                        }
                        // Outside the slots' lock and any job's context, and
                        // again before a job, in case newer work came between.
                        if retire_search || request.is_some() {
                            backdrop.retire_search(current.load(Ordering::Acquire));
                        }
                        let Some(request) = request else {
                            if worker_slots.lock().closed {
                                break;
                            } else {
                                continue;
                            }
                        };
                        let result = execute(&request.job, &request.context, &mut backdrop);
                        if let Some(result) = result {
                            let (published, old) = worker_slots.update(|slot| {
                                if slot.closed
                                    || request.context.generation.load(Ordering::Acquire)
                                        != request.context.expected
                                    || request.context.shutdown.load(Ordering::Acquire)
                                {
                                    return (false, Some(result));
                                }
                                let mut hold = request.hold;
                                hold.finish();
                                slot.held = Some(hold);
                                (true, slot.result.replace(result))
                            });
                            drop(old);
                            if published {
                                if let Some(wake) = &wake {
                                    wake.ping();
                                }
                            } else {
                                backdrop.retire_search(current.load(Ordering::Acquire));
                            }
                        }
                    }
                })
                .err()
                .map(|_| {
                    crate::locale::error("This computer cannot start the calculation worker", &[])
                });
            Self {
                slots,
                generation,
                shutdown,
                failure,
            }
        }
    }
    #[cfg(test)]
    pub fn failed_start() -> Self {
        let mut worker = Self::new(None);
        worker.failure = Some(crate::locale::error(
            "This computer cannot start the calculation worker",
            &[],
        ));
        worker
    }
    pub fn submit(&self, job: Job, replace: bool) {
        if let Some(reason) = &self.failure {
            self.slots
                .update(|slot| slot.result = Some(Result::Failed(reason.clone())));
            return;
        }
        let expected = if replace {
            self.generation.fetch_add(1, Ordering::AcqRel) + 1
        } else {
            self.generation.load(Ordering::Acquire)
        };
        let context = Context {
            generation: Arc::clone(&self.generation),
            expected,
            shutdown: Arc::clone(&self.shutdown),
            checkpoints: None,
        };
        self.slots.update(|slot| {
            slot.pending = Some(Request {
                job,
                context,
                hold: seeddesk_app_window::footage::Hold::new(),
            });
            if replace {
                slot.retire_search = true;
                if let Some(old) = slot.result.take() {
                    slot.retired.push(Retired::Reply(old));
                }
            }
        });
    }
    pub fn retire_analysis(&self, old: Arc<Analysis>) {
        if old.statement.is_none()
            && old.path.is_none()
            && old.definition.is_none()
            && old.members.is_empty()
            && old.vectors.is_none()
        {
            return;
        }
        self.slots
            .update(|slot| slot.retired.push(Retired::Analysis(old)));
    }
    pub fn retire_definitions(&self, old: Arc<Vec<Definition>>) {
        if old.is_empty() {
            return;
        }
        self.slots
            .update(|slot| slot.retired.push(Retired::Definitions(old)));
    }
    pub fn take(&self) -> Option<Result> {
        self.slots.update(|slot| {
            let result = slot.result.take();
            if result.is_some() {
                slot.held = None;
            }
            result
        })
    }
    pub fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.slots.update(|slot| {
            slot.pending = None;
            slot.held = None;
            slot.retire_search = true;
            if let Some(old) = slot.result.take() {
                slot.retired.push(Retired::Reply(old));
            }
        });
    }
    #[cfg(test)]
    pub fn take_job(&self) -> Option<Ticket> {
        self.slots.update(|slot| slot.pending.take()).map(Ticket)
    }
    #[cfg(test)]
    pub fn deliver(&self, result: Result) {
        self.slots.update(|slot| slot.result = Some(result));
    }
    /// Put down a plot's search left waiting for work newer work replaced,
    /// as the worker thread does.
    #[cfg(test)]
    fn retire_search(&self) {
        self.backdrop
            .borrow()
            .retire_search(self.generation.load(Ordering::Acquire));
    }
    #[cfg(test)]
    pub fn finish(&self, ticket: Ticket) -> Option<Result> {
        execute(
            &ticket.0.job,
            &ticket.0.context,
            &mut self.backdrop.borrow_mut(),
        )
    }
    #[cfg(test)]
    pub fn complete(&self) -> bool {
        assert!(self.manual);
        for old in self.slots.update(|slot| std::mem::take(&mut slot.retired)) {
            old.dispose();
        }
        let retire = self
            .slots
            .update(|slot| std::mem::take(&mut slot.retire_search));
        let Some(request) = self.slots.update(|slot| slot.pending.take()) else {
            if retire {
                self.retire_search();
            }
            return false;
        };
        self.retire_search();
        let result = execute(
            &request.job,
            &request.context,
            &mut self.backdrop.borrow_mut(),
        );
        // As the worker thread does: the finished work's hold waits beside
        // its result until the window takes it.
        let mut hold = request.hold;
        hold.finish();
        self.slots.update(|slot| {
            slot.held = result.is_some().then_some(hold);
            slot.result = result;
        });
        true
    }
}
impl Drop for Executor {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.slots.update(|slot| {
            slot.closed = true;
            slot.pending = None;
            if let Some(old) = slot.result.take() {
                slot.retired.push(Retired::Reply(old));
            }
        });
    }
}
fn execute(job: &Job, context: &Context, backdrop: &mut plot::Backdrop) -> Option<Result> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        context.within(|| match job {
            Job::Analyse {
                revision,
                view_revision,
                input,
                answer,
                angle,
                definitions,
            } => {
                let analysis = Arc::new(Analysis::after_answer(
                    answer.as_ref(),
                    input,
                    *angle,
                    definitions,
                ));
                let fit = crate::fitting::fitted(&analysis);
                let next = if let Some(definition) = &analysis.definition {
                    let mut next = (**definitions).clone();
                    next.retain(|old| old.name != definition.name);
                    next.push(definition.clone());
                    Arc::new(next)
                } else {
                    Arc::clone(definitions)
                };
                let programs = [
                    crate::shader::Precision::Single,
                    crate::shader::Precision::Double,
                ]
                .map(|precision| crate::shader::program(&analysis, precision).map(Arc::new));
                Result::Analysis {
                    revision: *revision,
                    view_revision: *view_revision,
                    analysis,
                    fit,
                    definitions: next,
                    programs,
                }
            }
            Job::Fit {
                revision,
                view_revision,
                analysis,
            } => Result::Fit {
                revision: *revision,
                view_revision: *view_revision,
                fit: crate::fitting::fitted(analysis),
            },
            Job::Plot {
                analysis,
                placed,
                serial,
                scale,
                on_card,
                pointer,
                probe,
                along,
            } => {
                let scene = Arc::new(plot::compute_scene(
                    backdrop,
                    analysis,
                    *placed,
                    *serial,
                    *scale,
                    *on_card,
                    *pointer,
                    *probe,
                    context.expected,
                    *along,
                ));
                backdrop.remember_computed(Arc::clone(&scene));
                Result::Plot(scene)
            }
        })
    })) {
        Ok(result) => Some(result),
        Err(panic) => {
            // The request's context is restored by now. A plot's search that
            // was being worked on for it is put down, never one for a newer
            // picture or newer work.
            if let Job::Plot {
                placed,
                serial,
                scale,
                on_card,
                along,
                ..
            } = job
            {
                backdrop.abort_search(
                    plot::identity(*placed, *serial, *scale, *on_card).running(*along),
                    context.expected,
                );
            }
            if panic.is::<Cancelled>() {
                return None;
            }
            let reason = panic
                .downcast_ref::<seeddesk_app_storage::guarded_stack::Unavailable>()
                .map_or(
                    crate::locale::error("This computer cannot finish the calculation", &[]),
                    |reason| {
                        crate::locale::error_with_detail(
                            crate::locale::owned(
                                "This computer cannot finish the calculation",
                                &[],
                                None,
                            ),
                            reason.0.clone(),
                            reason.0.clone(),
                        )
                    },
                );
            Some(Result::Failed(reason))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{analyse, assert_cancelled, parse_expr, parse_stmt};

    fn context(permits: usize) -> Context {
        Context {
            generation: Arc::new(AtomicU64::new(1)),
            expected: 1,
            shutdown: Arc::new(AtomicBool::new(false)),
            checkpoints: Some(Arc::new(AtomicUsize::new(permits))),
        }
    }

    fn analysis_job_at(revision: u64, view_revision: u64, input: &str) -> Job {
        Job::Analyse {
            revision,
            view_revision,
            input: Arc::from(input),
            answer: None,
            angle: Angle::Radians,
            definitions: Arc::new(Vec::new()),
        }
    }

    fn analysis_job(input: &str) -> Job {
        analysis_job_at(1, 1, input)
    }

    fn plot_job(
        analysis: Arc<Analysis>,
        placed: seeddesk_app_widgets::zoom_pan::Placed,
        serial: u64,
    ) -> Job {
        Job::Plot {
            analysis,
            placed,
            serial,
            scale: 1,
            on_card: false,
            pointer: None,
            probe: None,
            along: 1.0,
        }
    }

    #[track_caller]
    fn assert_cancelled_in<R>(ctx: &Context, work: impl FnOnce() -> R) {
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ctx.within(|| {
                let _ = work();
            });
        }))
        .unwrap_err();
        assert!(panic.is::<Cancelled>());
    }

    #[test]
    fn cancellation_aborts_series_running_tables_complex_exact_and_solver_jobs() {
        for input in [
            "sum(sin(k),k,1,1000000)",
            "iterate(z^2+0.1i,z,0,1000000)",
            "integral(exp(i*t),t,0,1000)",
            "primepi(1000000000000)",
            "x^8-10x^6+9x^4=0",
            "diff(sin(x)*x^3,x)",
        ] {
            assert!(
                execute(
                    &analysis_job(input),
                    &context(3),
                    &mut plot::Backdrop::default()
                )
                .is_none(),
                "{input}"
            );
        }
        let expr = parse_expr("sum(sin(k),k,1,100000)");
        assert_cancelled(200, || {
            crate::eval::evaluate(&expr, crate::eval::Point::ORIGIN, Angle::Radians)
        });
        let actual = crate::eval::evaluate(&expr, crate::eval::Point::ORIGIN, Angle::Radians);
        let expected = 50000.0_f64.sin() * 50000.5_f64.sin() / 0.5_f64.sin();
        assert!((actual - expected).abs() < 1e-10, "{actual} vs {expected}");
    }

    #[test]
    fn cancellation_reaches_numerical_walks_after_parsing() {
        let series = parse_expr("sum(k,k,1,10000)");
        assert_cancelled(12, || crate::exact::value(&series, Angle::Radians));
        let complex = parse_expr("int(e^(i*t),t,0,1000)");
        assert_cancelled(12, || {
            crate::complex::evaluate(
                &complex,
                crate::eval::Point::ORIGIN,
                Angle::Radians,
                crate::eval::ANSWER_TERMS,
            )
        });
        let equation = parse_stmt("sin(x)=0.5");
        assert_cancelled(12, || {
            crate::solve::solve(&equation, crate::expr::Var::X, Angle::Radians)
        });
        // A short derivative can finish within twelve checkpoints now that
        // the stack guard only carries context on actual continuations.
        // Exercise the derivative's cancellable argument walk instead.
        let input = (0..4)
            .map(|group| {
                format!(
                    "max({})",
                    (0..8)
                        .map(|n| format!("x+{}", group * 8 + n))
                        .collect::<Vec<_>>()
                        .join(",")
                )
            })
            .collect::<Vec<_>>()
            .join("+");
        let slope = parse_expr(&input);
        assert_cancelled(12, || {
            crate::derive::derivative(&slope, crate::derive::By::Axis(crate::expr::Var::X))
        });
    }

    #[test]
    fn realness_observes_generation_and_shutdown_after_entering_the_job() {
        let expr = parse_expr("sin(cos(x+y))");
        for shutdown in [false, true] {
            let active = context(usize::MAX);
            assert_cancelled_in(&active, || {
                // The job's initial checkpoint already succeeded. Its
                // next classifier entry must observe this invalidation.
                if shutdown {
                    active.shutdown.store(true, Ordering::Release);
                } else {
                    active.generation.fetch_add(1, Ordering::AcqRel);
                }
                crate::realness::real(&expr)
            });
        }
    }

    #[test]
    fn obsolete_nested_realness_work_leaves_only_the_latest_analysis() {
        let nested = (0..40).fold("x+y".to_owned(), |inner, level| {
            format!("{}({inner})", if level % 2 == 0 { "sin" } else { "cos" })
        });
        let input = format!("{nested}+i");
        // The retained two-variable subtree and added imaginary value take
        // the ordinary analysis path through realness into domain colouring.
        let analysis = analyse(&input);
        assert!(analysis.complex);
        assert_eq!(
            analysis.outcome,
            crate::analysis::Outcome::Domain { equation: false }
        );

        let worker = Executor::new(None);
        worker.submit(analysis_job(&input), true);
        let obsolete = worker.take_job().unwrap();
        worker.invalidate();
        worker.submit(analysis_job_at(2, 3, "2+3"), true);
        assert!(worker.finish(obsolete).is_none());
        assert!(worker.take().is_none());
        assert!(worker.complete());
        match worker.take().unwrap() {
            Result::Analysis {
                revision,
                view_revision,
                analysis,
                ..
            } => {
                assert_eq!((revision, view_revision), (2, 3));
                assert_eq!(analysis.outcome, crate::analysis::Outcome::Value(5.0));
            }
            _ => panic!("only the latest analysis may publish"),
        }
        assert!(worker.take().is_none());
        assert!(!worker.complete());
    }

    #[test]
    fn fitting_and_the_first_plot_sample_are_cancellable() {
        let analysis = Arc::new(analyse("sum(sin(k*x)/k,k,1,2000)"));
        assert!(execute(
            &Job::Fit {
                revision: 1,
                view_revision: 1,
                analysis: Arc::clone(&analysis)
            },
            &context(1),
            &mut plot::Backdrop::default()
        )
        .is_none());
        let placed = crate::camera::starting().place(crate::geom::Rect::new(0, 0, 80, 80), None);
        assert!(execute(
            &plot_job(analysis, placed, 1),
            &context(0),
            &mut plot::Backdrop::default()
        )
        .is_none());
    }

    #[test]
    fn replacing_work_asks_the_worker_once_to_put_down_a_waiting_search() {
        let worker = Executor::new(None);
        worker.submit(analysis_job("1+1"), false);
        assert!(!worker.slots.lock().retire_search, "the same work goes on");
        for _ in 0..3 {
            worker.submit(analysis_job("1+2"), true);
        }
        assert!(worker.slots.lock().retire_search);
        assert!(worker.complete());
        assert!(!worker.slots.lock().retire_search);
        worker.invalidate();
        assert!(worker.slots.lock().retire_search);
        assert!(!worker.complete());
        assert!(!worker.slots.lock().retire_search);
    }

    #[test]
    fn a_cancelled_plot_puts_down_its_own_search_and_no_other() {
        let analysis = Arc::new(analyse("z^6 - 0.2^6"));
        let placed = crate::camera::starting().place(crate::geom::Rect::new(0, 0, 240, 160), None);
        let mut backdrop = plot::Backdrop::default();
        backdrop.search_running_for_test(&analysis, placed, 1, 1);
        // Another picture's request, cancelled, leaves this search be.
        assert!(execute(
            &plot_job(Arc::clone(&analysis), placed, 2),
            &context(0),
            &mut backdrop
        )
        .is_none());
        assert_eq!(backdrop.search_for_test(), "running");
        // Its own request, cancelled before it could start, puts it down.
        assert!(execute(&plot_job(analysis, placed, 1), &context(0), &mut backdrop).is_none());
        assert_eq!(backdrop.search_for_test(), "aborted");
    }

    #[test]
    fn edits_replace_one_pending_slot_and_close_cancels_a_taken_job() {
        let worker = Executor::new(None);
        worker.submit(analysis_job("1+1"), true);
        let active = worker.take_job().unwrap();
        for _ in 0..1000 {
            worker.submit(analysis_job("2+2"), true);
        }
        assert!(worker.slots.lock().pending.is_some());
        assert!(worker.finish(active).is_none());
        let active = worker.take_job().unwrap();
        let cancellation = active.0.context.clone();
        drop(worker);
        assert!(cancellation.shutdown.load(Ordering::Acquire));
        assert!(execute(&active.0.job, &cancellation, &mut plot::Backdrop::default()).is_none());
    }
}

//! Continue deep recursive walks on fresh stacks without a content ceiling.
use std::cell::Cell;
use std::thread;

thread_local! {
    static DEPTH: Cell<usize> = const { Cell::new(0) };
    static OWN_THREAD: Cell<bool> = const { Cell::new(false) };
    #[cfg(any(test, feature = "test-support"))]
    static FAIL_START: Cell<bool> = const { Cell::new(false) };
}

/// The machine could not provide another stack. Callers may catch this
/// specific panic and keep the person's input while reporting its reason.
#[derive(Debug)]
pub struct Unavailable(pub String);

struct Level;
impl Drop for Level {
    fn drop(&mut self) {
        DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

/// Run in place for ordinary depth, continuing on a scoped 16 MiB stack at
/// 128 guarded levels on outside threads or 2048 on continuation threads.
/// Borrowed inputs and outputs stay within their scope; panics propagate.
pub fn grow<R: Send, F: FnOnce() -> R + Send>(work: F) -> R {
    grow_with(work, || |work: F| work())
}

/// As `grow`, preparing thread-local context only when a continuation is
/// needed. `prepare` runs on the calling thread; its returned closure wraps
/// the work on the fresh thread.
pub fn grow_with<R, F, C>(work: F, prepare: impl FnOnce() -> C) -> R
where
    R: Send,
    F: FnOnce() -> R + Send,
    C: FnOnce(F) -> R + Send,
{
    let limit = if OWN_THREAD.get() { 2048 } else { 128 };
    if DEPTH.get() < limit {
        DEPTH.set(DEPTH.get() + 1);
        let _level = Level;
        return work();
    }
    #[cfg(any(test, feature = "test-support"))]
    if FAIL_START.get() {
        std::panic::panic_any(Unavailable(
            "This computer cannot work out a line this deep".to_owned(),
        ));
    }
    let continuation = prepare();
    thread::scope(|scope| {
        let task = thread::Builder::new()
            .name("deep-walk".to_owned())
            .stack_size(16 * 1024 * 1024)
            .spawn_scoped(scope, || {
                OWN_THREAD.set(true);
                DEPTH.set(1);
                let _level = Level;
                continuation(work)
            })
            .unwrap_or_else(|_| {
                std::panic::panic_any(Unavailable(
                    "This computer cannot work out a line this deep".to_owned(),
                ))
            });
        match task.join() {
            Ok(result) => result,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

/// Exercise resource exhaustion deterministically, scoped to this thread.
/// The next continuation fails rather than relying on host thread limits.
#[cfg(any(test, feature = "test-support"))]
pub fn with_unavailable_stack<R>(work: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            FAIL_START.set(self.0);
        }
    }
    let _restore = Restore(FAIL_START.replace(true));
    work()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn depth(left: usize) -> usize {
        grow(|| if left == 0 { 0 } else { 1 + depth(left - 1) })
    }
    #[test]
    fn deep_work_continues_and_borrowed_results_return() {
        let found = depth(10_000);
        assert_eq!(found, 10_000);
        assert_eq!(DEPTH.get(), 0);
        let text = String::from("borrowed");
        assert_eq!(grow(|| text.as_str()), "borrowed");
    }
    #[test]
    fn ordinary_work_never_prepares_a_continuation_context() {
        let prepared = Cell::new(false);
        assert_eq!(
            grow_with((|| 7) as fn() -> i32, || {
                prepared.set(true);
                |f: fn() -> i32| f()
            }),
            7
        );
        assert!(!prepared.get());
    }
    #[test]
    fn failed_continuations_restore_the_depth() {
        let panic = std::panic::catch_unwind(|| with_unavailable_stack(|| depth(129))).unwrap_err();
        assert!(panic
            .downcast_ref::<Unavailable>()
            .unwrap()
            .0
            .contains("line this deep"));
        assert_eq!(DEPTH.get(), 0);
        assert_eq!(depth(129), 129);
    }
}

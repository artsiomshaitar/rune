//! Work for the main thread from anywhere: the main dispatch queue, which the event loop drains.

#![allow(unsafe_code)]

#[link(name = "System", kind = "dylib")]
unsafe extern "C" {
    static _dispatch_main_q: u8;
    fn dispatch_async_f(queue: *const u8, context: *mut std::ffi::c_void, work: extern "C" fn(*mut std::ffi::c_void));
    #[cfg(target_os = "tvos")]
    fn dispatch_time(when: u64, delta: i64) -> u64;
    #[cfg(target_os = "tvos")]
    fn dispatch_after_f(when: u64, queue: *const u8, context: *mut std::ffi::c_void, work: extern "C" fn(*mut std::ffi::c_void));
}

type Job = Box<dyn FnOnce() + Send>;

/// Runs one job `on_main` queued. A panicking job is caught here: unwinding out of this
/// `extern "C"` function into libdispatch would abort the process.
extern "C" fn run(context: *mut std::ffi::c_void) {
    // SAFETY: `context` is the box `on_main` or `on_main_after` leaked, delivered exactly once.
    let job = unsafe { Box::from_raw(context.cast::<Job>()) };
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
        eprintln!("rune: main-queue job panicked");
    }
}

/// Run `f` on the main queue, which the window event loop drains.
pub fn on_main(f: impl FnOnce() + Send + 'static) {
    let job: Job = Box::new(f);
    let context = Box::into_raw(Box::new(job)).cast();
    // SAFETY: the main queue outlives the process; `run` frees `context`.
    unsafe { dispatch_async_f(&raw const _dispatch_main_q, context, run) };
}

/// Run `f` on the main queue `secs` seconds from now.
#[cfg(target_os = "tvos")]
pub fn on_main_after(secs: f64, f: impl FnOnce() + Send + 'static) {
    let job: Job = Box::new(f);
    let context = Box::into_raw(Box::new(job)).cast();
    let delta = (secs.max(0.0) * 1e9) as i64;
    // SAFETY: as `on_main`; `dispatch_time(DISPATCH_TIME_NOW, delta)` is `delta` ns from now.
    unsafe { dispatch_after_f(dispatch_time(0, delta), &raw const _dispatch_main_q, context, run) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    fn leak(job: impl FnOnce() + Send + 'static) -> *mut std::ffi::c_void {
        let job: Job = Box::new(job);
        Box::into_raw(Box::new(job)).cast()
    }

    #[test]
    fn main_queue_job_that_panics_is_contained_in_run() {
        // Without the catch, the panic unwinds out of `extern "C" fn run` and aborts the process.
        run(leak(|| panic!("boom")));
    }

    #[test]
    fn main_queue_run_calls_and_frees_each_job_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let held = Arc::new(());
        let (count, keep) = (calls.clone(), held.clone());
        run(leak(move || {
            let _keep = keep;
            count.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(Arc::strong_count(&held), 1, "the job's captures drop with it");
        // A panicking job still frees what it captured.
        let keep = held.clone();
        run(leak(move || {
            let _keep = keep;
            panic!("boom");
        }));
        assert_eq!(Arc::strong_count(&held), 1);
    }
}

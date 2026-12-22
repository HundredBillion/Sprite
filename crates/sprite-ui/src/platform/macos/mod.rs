//! Native macOS platform backend (`AppKit`, `Metal`, `CVDisplayLink`, `CoreText`).

mod app;
mod display_link;
mod input;
mod text;
mod window;

use std::cell::RefCell;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;

use core_foundation::base::{CFIndex, TCFType};
use core_foundation::runloop::{
    CFRunLoop, CFRunLoopSource, CFRunLoopSourceContext, CFRunLoopSourceCreate,
    CFRunLoopSourceInvalidate, CFRunLoopSourceRef, CFRunLoopSourceSignal, CFRunLoopWakeUp,
    kCFRunLoopCommonModes,
};
use parking_lot::Mutex;

pub use app::{MacDisplay, MacPlatform};
pub use text::CoreTextBackend;
pub use window::MacWindow;

/// Executes `f` inside `std::panic::catch_unwind`, returning `default` if a Rust panic
/// occurs so panics never unwind across the Objective-C ABI boundary.
pub(crate) fn guard_objc<T>(default: T, f: impl FnOnce() -> T) -> T {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(value) => value,
        Err(payload) => {
            let msg = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("non-string panic");
            eprintln!("sprite-ui macOS callback caught Rust panic: {msg}");
            default
        }
    }
}

/// Temporarily takes a callback or slot out of `state_rc` so no `RefCell` borrow is held
/// across re-entrant callbacks, restoring it via an RAII `Drop` guard on normal return or unwind.
pub(crate) fn with_taken_state_slot<S, T, R>(
    state_rc: &Rc<RefCell<S>>,
    take: impl FnOnce(&mut S) -> Option<T>,
    restore: impl FnOnce(&mut S, T),
    default: impl FnOnce() -> R,
    f: impl FnOnce(&mut T) -> R,
) -> R {
    struct Guard<'a, S, T, RFn: FnOnce(&mut S, T)> {
        state_rc: &'a Rc<RefCell<S>>,
        val: Option<T>,
        restore: Option<RFn>,
    }

    impl<S, T, RFn: FnOnce(&mut S, T)> Drop for Guard<'_, S, T, RFn> {
        fn drop(&mut self) {
            if let (Some(val), Some(restore)) = (self.val.take(), self.restore.take())
                && let Ok(mut state) = self.state_rc.try_borrow_mut()
            {
                restore(&mut state, val);
            }
        }
    }

    let val_opt = {
        let mut state = state_rc.borrow_mut();
        take(&mut state)
    };
    let Some(val) = val_opt else {
        return default();
    };
    let mut guard = Guard {
        state_rc,
        val: Some(val),
        restore: Some(restore),
    };
    let Some(val_ref) = guard.val.as_mut() else {
        return default();
    };
    f(val_ref)
}

struct RunLoopCallback {
    cb: Arc<dyn Fn() + Send + Sync>,
}

extern "C" fn retain_run_loop_callback(info: *const c_void) -> *const c_void {
    if !info.is_null() {
        // SAFETY: `info` was created via `Arc::into_raw` for `RunLoopCallback`.
        unsafe {
            Arc::increment_strong_count(info.cast::<RunLoopCallback>());
        }
    }
    info
}

extern "C" fn release_run_loop_callback(info: *const c_void) {
    if !info.is_null() {
        // SAFETY: `info` was created via `Arc::into_raw` for `RunLoopCallback`.
        unsafe {
            Arc::decrement_strong_count(info.cast::<RunLoopCallback>());
        }
    }
}

extern "C" fn perform_run_loop_callback(info: *const c_void) {
    if info.is_null() {
        return;
    }
    // SAFETY: `info` is kept alive by CoreFoundation's `retain`/`release` callbacks.
    let cb = unsafe { Arc::clone(&(*info.cast::<RunLoopCallback>()).cb) };
    guard_objc((), || cb());
}

/// Thread-safe handle for signaling a [`MainRunLoopSource`] from any thread.
#[derive(Clone)]
pub(crate) struct RunLoopSignal {
    source_addr: Arc<Mutex<Option<usize>>>,
    run_loop: CFRunLoop,
}

impl RunLoopSignal {
    /// Marks the associated `CFRunLoopSource` as ready and wakes the main `CFRunLoop`.
    pub(crate) fn signal(&self) {
        let guard = self.source_addr.lock();
        if let Some(addr) = *guard {
            let source_ref = addr as CFRunLoopSourceRef;
            // SAFETY: holding `source_addr` mutex across both calls guarantees
            // `MainRunLoopSource::drop` cannot invalidate or CFRelease `source_ref` concurrently.
            unsafe {
                CFRunLoopSourceSignal(source_ref);
                CFRunLoopWakeUp(self.run_loop.as_concrete_TypeRef());
            }
        }
        drop(guard);
    }
}

/// Main-thread `CFRunLoopSource` attached to the main `CFRunLoop` in `kCFRunLoopCommonModes`.
pub(crate) struct MainRunLoopSource {
    source: CFRunLoopSource,
    signal_handle: RunLoopSignal,
}

impl MainRunLoopSource {
    /// Creates and attaches a `CFRunLoopSource` on `CFRunLoopGetMain()` in `kCFRunLoopCommonModes`.
    pub(crate) fn new(order: CFIndex, callback: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        let holder = Arc::new(RunLoopCallback { cb: callback });
        let info = Arc::into_raw(holder) as *mut c_void;
        let mut ctx = CFRunLoopSourceContext {
            version: 0,
            info,
            retain: Some(retain_run_loop_callback),
            release: Some(release_run_loop_callback),
            copyDescription: None,
            equal: None,
            hash: None,
            schedule: None,
            cancel: None,
            perform: perform_run_loop_callback,
        };
        // SAFETY: `ctx` is valid for the duration of `CFRunLoopSourceCreate`.
        let source_ref = unsafe { CFRunLoopSourceCreate(std::ptr::null(), order, &mut ctx) };
        // CoreFoundation retained `info` during `CFRunLoopSourceCreate`; balance our initial `into_raw`.
        // SAFETY: balances `Arc::into_raw` above.
        unsafe {
            Arc::decrement_strong_count(info.cast::<RunLoopCallback>());
        }
        if source_ref.is_null() {
            return None;
        }
        // SAFETY: `source_ref` was returned by a `Create` function with +1 retain count.
        let source = unsafe { CFRunLoopSource::wrap_under_create_rule(source_ref) };
        let run_loop = CFRunLoop::get_main();
        // SAFETY: `kCFRunLoopCommonModes` is a valid CFRunLoopMode constant.
        unsafe {
            run_loop.add_source(&source, kCFRunLoopCommonModes);
        }
        let signal_handle = RunLoopSignal {
            source_addr: Arc::new(Mutex::new(Some(source.as_concrete_TypeRef() as usize))),
            run_loop,
        };
        Some(Self {
            source,
            signal_handle,
        })
    }

    /// Returns a `Send + Sync` cloneable signal handle for cross-thread wakeups.
    pub(crate) fn signal_handle(&self) -> RunLoopSignal {
        self.signal_handle.clone()
    }
}

impl Drop for MainRunLoopSource {
    fn drop(&mut self) {
        let mut guard = self.signal_handle.source_addr.lock();
        *guard = None;
        // SAFETY: invalidating and removing a retained `CFRunLoopSource` from `run_loop` is safe.
        unsafe {
            CFRunLoopSourceInvalidate(self.source.as_concrete_TypeRef());
            self.signal_handle
                .run_loop
                .remove_source(&self.source, kCFRunLoopCommonModes);
        }
        drop(guard);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn catch_unwind_guard_objc_prevents_panic_unwind() {
        let ok_val = guard_objc(0_i32, || 42);
        assert_eq!(ok_val, 42);

        let panicked_val = guard_objc(-1_i32, || {
            panic!("simulated panic across objc abi");
        });
        assert_eq!(panicked_val, -1);
    }

    #[test]
    fn main_runloop_source_signal_constructs_and_drops_cleanly() {
        let count = Arc::new(AtomicUsize::new(0));
        let count_c = Arc::clone(&count);
        let source = MainRunLoopSource::new(
            0,
            Arc::new(move || {
                count_c.fetch_add(1, Ordering::SeqCst);
            }),
        );
        assert!(source.is_some());
        if let Some(src) = source {
            src.signal_handle().signal();
            drop(src);
        }
    }
}

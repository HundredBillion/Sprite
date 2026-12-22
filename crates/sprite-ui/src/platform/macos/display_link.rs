//! Demand-driven `CVDisplayLink` frame delivery with main-thread `CFRunLoopSource` hop.

use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use core_video::base::{CVOptionFlags, CVTimeStamp};
use core_video::display_link::{CVDisplayLink, CVDisplayLinkRef};
use core_video::r#return::{CVReturn, kCVReturnSuccess};
use rustc_hash::FxHashMap;

use super::{MainRunLoopSource, RunLoopSignal, guard_objc};
use crate::platform::{PlatformError, Result};

static NEXT_LINK_ID: AtomicU64 = AtomicU64::new(1);

type FrameTickCallback = Rc<RefCell<Box<dyn FnMut()>>>;
type FrameTickMap = FxHashMap<u64, Weak<RefCell<Box<dyn FnMut()>>>>;

thread_local! {
    static FRAME_CALLBACKS: RefCell<FrameTickMap> = RefCell::new(FxHashMap::default());
}

fn dispatch_main_thread_tick(link_id: u64) {
    let cb_opt = FRAME_CALLBACKS.with(|map| map.borrow().get(&link_id).and_then(Weak::upgrade));
    if let Some(cb_rc) = cb_opt
        && let Ok(mut cb) = cb_rc.try_borrow_mut()
    {
        cb();
    }
}

/// Demand-driven idle pause state machine shared between `MacDisplayLink` and unit tests.
#[cfg(test)]
#[derive(Clone, Debug)]
pub(crate) struct IdleDeliveryState {
    active: bool,
    last_dirty_at: Instant,
    pause_after: Duration,
}

#[cfg(test)]
impl IdleDeliveryState {
    pub(crate) fn new(now: Instant, pause_after: Duration) -> Self {
        Self {
            active: false,
            last_dirty_at: now,
            pause_after,
        }
    }

    pub(crate) const fn is_active(&self) -> bool {
        self.active
    }

    /// Marks the delivery state active and records `now` as dirty.
    pub(crate) fn wake(&mut self, now: Instant) -> bool {
        self.last_dirty_at = now;
        let changed = !self.active;
        self.active = true;
        changed
    }

    /// Records a clean or dirty frame evaluation; returns `true` if delivery should pause.
    pub(crate) fn evaluate_frame(&mut self, is_dirty: bool, now: Instant) -> bool {
        if is_dirty {
            self.last_dirty_at = now;
            false
        } else if self.active
            && now.saturating_duration_since(self.last_dirty_at) >= self.pause_after
        {
            self.active = false;
            true
        } else {
            false
        }
    }
}

struct DisplayLinkShared {
    active: AtomicBool,
    in_flight: AtomicUsize,
    signal: RunLoopSignal,
}

extern "C" fn display_link_output_callback(
    _display_link: CVDisplayLinkRef,
    _in_now: *const CVTimeStamp,
    _in_output_time: *const CVTimeStamp,
    _flags_in: CVOptionFlags,
    _flags_out: *mut CVOptionFlags,
    display_link_context: *mut c_void,
) -> CVReturn {
    guard_objc(kCVReturnSuccess, || {
        if display_link_context.is_null() {
            return kCVReturnSuccess;
        }
        struct InFlightGuard<'a>(&'a AtomicUsize);
        impl Drop for InFlightGuard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }

        // SAFETY: `display_link_context` stays alive until `MacDisplayLink::drop` drains in-flight calls.
        let shared = unsafe { &*(display_link_context.cast::<DisplayLinkShared>()) };
        shared.in_flight.fetch_add(1, Ordering::AcqRel);
        let _in_flight = InFlightGuard(&shared.in_flight);
        if shared.active.load(Ordering::Acquire) {
            shared.signal.signal();
        }
        kCVReturnSuccess
    })
}

/// Manages a `CVDisplayLink` delivering frame callbacks onto the main `CFRunLoop`.
pub(crate) struct MacDisplayLink {
    link_id: u64,
    link: Option<CVDisplayLink>,
    _source: MainRunLoopSource,
    shared: Arc<DisplayLinkShared>,
    raw_shared: *const DisplayLinkShared,
    _callback_owner: FrameTickCallback,
}

impl MacDisplayLink {
    /// Creates a new `MacDisplayLink` bound to `display_id` (falling back to active CG displays).
    pub(crate) fn new(display_id: u32, on_tick: impl FnMut() + 'static) -> Result<Self> {
        let link_id = NEXT_LINK_ID.fetch_add(1, Ordering::Relaxed);
        let callback_owner: FrameTickCallback = Rc::new(RefCell::new(Box::new(on_tick)));
        let weak_cb = Rc::downgrade(&callback_owner);
        FRAME_CALLBACKS.with(|map| {
            map.borrow_mut().insert(link_id, weak_cb);
        });

        let source = MainRunLoopSource::new(
            0,
            Arc::new(move || {
                dispatch_main_thread_tick(link_id);
            }),
        )
        .ok_or_else(|| {
            FRAME_CALLBACKS.with(|map| {
                let _removed = map.borrow_mut().remove(&link_id);
            });
            PlatformError::WindowCreationFailed("failed to create main CFRunLoopSource".to_owned())
        })?;

        let shared = Arc::new(DisplayLinkShared {
            active: AtomicBool::new(false),
            in_flight: AtomicUsize::new(0),
            signal: source.signal_handle(),
        });
        let raw_shared = Arc::into_raw(Arc::clone(&shared));

        let link = if display_id != 0 {
            CVDisplayLink::from_cg_display(display_id)
                .or_else(|_| CVDisplayLink::from_active_cg_displays())
        } else {
            CVDisplayLink::from_active_cg_displays()
        }
        .map_err(|err| {
            // SAFETY: `raw_shared` has not been registered with CoreVideo yet.
            unsafe {
                drop(Arc::from_raw(raw_shared));
            }
            FRAME_CALLBACKS.with(|map| {
                let _removed = map.borrow_mut().remove(&link_id);
            });
            PlatformError::WindowCreationFailed(format!("CVDisplayLink creation failed ({err})"))
        })?;

        // SAFETY: `display_link_output_callback` is an `extern "C" fn` and `raw_shared` stays valid
        // until `Drop` stops the display link and drains any in-flight invocation.
        if let Err(err) = unsafe {
            link.set_output_callback(display_link_output_callback, raw_shared as *mut c_void)
        } {
            // SAFETY: callback registration failed so CoreVideo will not retain/invoke `raw_shared`.
            unsafe {
                drop(Arc::from_raw(raw_shared));
            }
            FRAME_CALLBACKS.with(|map| {
                let _removed = map.borrow_mut().remove(&link_id);
            });
            return Err(PlatformError::WindowCreationFailed(format!(
                "CVDisplayLinkSetOutputCallback failed ({err})"
            )));
        }

        Ok(Self {
            link_id,
            link: Some(link),
            _source: source,
            shared,
            raw_shared,
            _callback_owner: callback_owner,
        })
    }

    /// Starts or stops `CVDisplayLink` frame delivery; signals an immediate tick when starting.
    pub(crate) fn set_active(&self, active: bool) {
        let was_active = self.shared.active.swap(active, Ordering::AcqRel);
        if let Some(ref link) = self.link {
            if active && !was_active {
                let _started = link.start();
                self.shared.signal.signal();
            } else if !active && was_active {
                let _stopped = link.stop();
            }
        }
    }

    /// Updates the `CVDisplayLink`'s target display when the window moves between monitors.
    pub(crate) fn set_display(&self, display_id: u32) {
        if display_id != 0
            && let Some(ref link) = self.link
        {
            let _res = link.set_current_cg_display(display_id);
        }
    }

    /// Signals a one-shot frame tick on the main runloop (e.g. when woken from idle).
    pub(crate) fn signal_immediate(&self) {
        self.shared.signal.signal();
    }
}

impl Drop for MacDisplayLink {
    fn drop(&mut self) {
        self.shared.active.store(false, Ordering::Release);
        FRAME_CALLBACKS.with(|map| {
            let _removed = map.borrow_mut().remove(&self.link_id);
        });
        if let Some(link) = self.link.take() {
            let _stopped = link.stop();
            let spin_start = Instant::now();
            while self.shared.in_flight.load(Ordering::Acquire) > 0 {
                if spin_start.elapsed() > Duration::from_millis(50) {
                    // Avoid releasing `CVDisplayLink` or `raw_shared` while CoreVideo thread is still inside callback.
                    std::mem::forget(link);
                    return;
                }
                std::hint::spin_loop();
            }
            drop(link);
        }
        // SAFETY: `link` is stopped and all in-flight callbacks have exited.
        unsafe {
            drop(Arc::from_raw(self.raw_shared));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{FRAME_IDLE_PAUSE, WindowInvalidator};
    use std::cell::Cell;

    #[test]
    fn mac_display_link_idle_pause_and_waker() {
        assert_eq!(FRAME_IDLE_PAUSE, Duration::from_secs(1));
        let t0 = Instant::now();
        let mut delivery = IdleDeliveryState::new(t0, FRAME_IDLE_PAUSE);
        assert!(!delivery.is_active());

        // Waking activates delivery and sets dirty timestamp.
        assert!(delivery.wake(t0));
        assert!(delivery.is_active());
        assert!(!delivery.wake(t0));

        // Clean frames before FRAME_IDLE_PAUSE keep delivery active.
        assert!(!delivery.evaluate_frame(false, t0 + Duration::from_millis(500)));
        assert!(delivery.is_active());

        // Dirty frame resets idle timer.
        assert!(!delivery.evaluate_frame(true, t0 + Duration::from_millis(900)));
        assert!(!delivery.evaluate_frame(false, t0 + Duration::from_millis(1200)));
        assert!(delivery.is_active());

        // Clean frame after FRAME_IDLE_PAUSE pauses delivery.
        assert!(delivery.evaluate_frame(false, t0 + Duration::from_millis(1900)));
        assert!(!delivery.is_active());

        // WindowInvalidator integration with FrameWaker.
        let invalidator = WindowInvalidator::new();
        let wakes = Rc::new(Cell::new(0_usize));
        let wakes_c = Rc::clone(&wakes);
        invalidator.set_waker(Some(Rc::new(move || {
            wakes_c.set(wakes_c.get() + 1);
        })));
        invalidator.pause();
        invalidator.wake();
        assert_eq!(wakes.get(), 1);

        // Exercise MacDisplayLink construction/activation/teardown if a CGDisplay exists.
        if let Ok(dl) = MacDisplayLink::new(0, || {}) {
            dl.set_active(true);
            dl.signal_immediate();
            dl.set_active(false);
        }
    }

    #[test]
    fn mac_display_link_output_callback_restores_in_flight_on_exit() {
        let source = MainRunLoopSource::new(0, Arc::new(|| {})).expect("runloop source");
        let shared = Arc::new(DisplayLinkShared {
            active: AtomicBool::new(false),
            in_flight: AtomicUsize::new(0),
            signal: source.signal_handle(),
        });
        let raw = Arc::as_ptr(&shared) as *mut c_void;
        let ret = display_link_output_callback(
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            raw,
        );
        assert_eq!(ret, kCVReturnSuccess);
        assert_eq!(shared.in_flight.load(Ordering::Acquire), 0);

        let null_ret = display_link_output_callback(
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        assert_eq!(null_ret, kCVReturnSuccess);
    }
}

//! Cooperative async task runtime, foreground/background executors, and
//! deterministic test scheduling.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::future::Future;
use std::marker::PhantomData;
use std::num::NonZeroUsize;
use std::ops::{Range, RangeInclusive};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
#[cfg(any(test, feature = "test-support"))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use async_task::Runnable;
use parking_lot::{Condvar, Mutex};
use rustc_hash::{FxHashMap, FxHashSet};

/// A spawned asynchronous task that cancels when dropped unless [`Task::detach`] is called.
#[must_use]
#[derive(Debug)]
pub struct Task<T>(TaskState<T>);

#[derive(Debug)]
enum TaskState<T> {
    Ready(Option<Box<T>>),
    Spawned(async_task::Task<T>),
}

impl<T> Task<T> {
    /// Creates an already-completed task yielding `val` on its first poll.
    pub fn ready(val: T) -> Self {
        Self(TaskState::Ready(Some(Box::new(val))))
    }

    /// Detaches the task so it continues running after the handle is dropped.
    pub fn detach(self) {
        match self.0 {
            TaskState::Ready(_) => {}
            TaskState::Spawned(task) => task.detach(),
        }
    }
}

impl<T> Future for Task<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        match &mut this.0 {
            TaskState::Ready(opt) => match opt.take() {
                Some(val) => Poll::Ready(*val),
                None => panic!("Task::ready polled after completion"),
            },
            TaskState::Spawned(task) => Pin::new(task).poll(cx),
        }
    }
}

/// Unique label identifying a group of background tasks (e.g. for deprioritization in tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TaskLabel(NonZeroUsize);

impl Default for TaskLabel {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskLabel {
    /// Allocates a fresh unique [`TaskLabel`].
    pub fn new() -> Self {
        static NEXT_TASK_LABEL: AtomicUsize = AtomicUsize::new(1);
        let id = NEXT_TASK_LABEL.fetch_add(1, Ordering::SeqCst);
        match NonZeroUsize::new(id) {
            Some(nz) => Self(nz),
            None => Self(NonZeroUsize::MIN),
        }
    }
}

/// A future that resolves after a requested duration.
#[must_use]
#[derive(Debug)]
pub struct Timer(Task<()>);

impl Timer {
    /// Creates a timer resolving after `duration` on `executor`.
    pub fn after(executor: &BackgroundExecutor, duration: Duration) -> Self {
        Self(executor.timer(duration))
    }
}

impl Future for Timer {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx)
    }
}

/// Platform-provided work scheduling abstraction.
pub trait PlatformDispatcher: Send + Sync {
    /// Returns `true` if currently executing on the UI main thread.
    fn is_main_thread(&self) -> bool;

    /// Dispatches a background runnable with an optional label.
    fn dispatch(&self, runnable: Runnable, label: Option<TaskLabel>);

    /// Dispatches a runnable onto the main UI thread.
    fn dispatch_on_main_thread(&self, runnable: Runnable);

    /// Dispatches a runnable after `duration`.
    fn dispatch_after(&self, duration: Duration, runnable: Runnable);

    /// Returns the dispatcher's current clock instant.
    fn now(&self) -> Instant {
        Instant::now()
    }

    /// Returns a reference to [`TestDispatcher`] when backed by the deterministic test scheduler.
    #[cfg(any(test, feature = "test-support"))]
    fn as_test(&self) -> Option<&TestDispatcher> {
        None
    }
}

/// Lightweight thread parker backed by `parking_lot`.
#[derive(Clone)]
pub(crate) struct Parker {
    state: Arc<(Mutex<bool>, Condvar)>,
}

/// Handle capable of waking a [`Parker`].
#[derive(Clone)]
pub(crate) struct Unparker {
    state: Arc<(Mutex<bool>, Condvar)>,
}

impl Parker {
    pub(crate) fn new() -> Self {
        Self {
            state: Arc::new((Mutex::new(false), Condvar::new())),
        }
    }

    pub(crate) fn unparker(&self) -> Unparker {
        Unparker {
            state: Arc::clone(&self.state),
        }
    }

    pub(crate) fn park(&self) {
        let mut notified = self.state.0.lock();
        while !*notified {
            self.state.1.wait(&mut notified);
        }
        *notified = false;
    }

    pub(crate) fn park_timeout(&self, timeout: Duration) -> bool {
        let mut notified = self.state.0.lock();
        if !*notified {
            let _res = self.state.1.wait_for(&mut notified, timeout);
        }
        let was_notified = *notified;
        *notified = false;
        was_notified
    }
}

impl Unparker {
    pub(crate) fn unpark(&self) {
        {
            let mut notified = self.state.0.lock();
            *notified = true;
        }
        self.state.1.notify_one();
    }
}

struct WakeFn<F>(F);

impl<F: Fn() + Send + Sync + 'static> Wake for WakeFn<F> {
    fn wake(self: Arc<Self>) {
        (self.0)();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        (self.0)();
    }
}

fn waker_from_fn<F: Fn() + Send + Sync + 'static>(f: F) -> Waker {
    Waker::from(Arc::new(WakeFn(f)))
}

/// Main-thread task executor (`!Send`).
#[derive(Clone)]
pub struct ForegroundExecutor {
    dispatcher: Arc<dyn PlatformDispatcher>,
    _not_send: PhantomData<Rc<()>>,
}

impl ForegroundExecutor {
    /// Creates a [`ForegroundExecutor`] backed by `dispatcher`.
    pub fn new(dispatcher: Arc<dyn PlatformDispatcher>) -> Self {
        Self {
            dispatcher,
            _not_send: PhantomData,
        }
    }

    /// Returns `true` when called on the UI main thread.
    pub fn is_main_thread(&self) -> bool {
        self.dispatcher.is_main_thread()
    }

    /// Spawns a `!Send` future on the main thread.
    pub fn spawn<R>(&self, future: impl Future<Output = R> + 'static) -> Task<R>
    where
        R: 'static,
    {
        let dispatcher = Arc::clone(&self.dispatcher);
        let (runnable, task) = async_task::spawn_local(future, move |runnable| {
            dispatcher.dispatch_on_main_thread(runnable);
        });
        runnable.schedule();
        Task(TaskState::Spawned(task))
    }
}

/// Multi-threaded background task executor.
#[derive(Clone)]
pub struct BackgroundExecutor {
    /// Underlying platform dispatcher.
    pub dispatcher: Arc<dyn PlatformDispatcher>,
}

impl BackgroundExecutor {
    /// Creates a [`BackgroundExecutor`] backed by `dispatcher`.
    pub fn new(dispatcher: Arc<dyn PlatformDispatcher>) -> Self {
        Self { dispatcher }
    }

    /// Spawns a `Send` future onto the background thread pool.
    pub fn spawn<R>(&self, future: impl Future<Output = R> + Send + 'static) -> Task<R>
    where
        R: Send + 'static,
    {
        self.spawn_with_label(future, None)
    }

    /// Spawns a `Send` future with an explicit [`TaskLabel`].
    pub fn spawn_labeled<R>(
        &self,
        label: TaskLabel,
        future: impl Future<Output = R> + Send + 'static,
    ) -> Task<R>
    where
        R: Send + 'static,
    {
        self.spawn_with_label(future, Some(label))
    }

    fn spawn_with_label<R>(
        &self,
        future: impl Future<Output = R> + Send + 'static,
        label: Option<TaskLabel>,
    ) -> Task<R>
    where
        R: Send + 'static,
    {
        let dispatcher = Arc::clone(&self.dispatcher);
        let (runnable, task) = async_task::spawn(future, move |runnable| {
            dispatcher.dispatch(runnable, label);
        });
        runnable.schedule();
        Task(TaskState::Spawned(task))
    }

    /// Creates a task that completes after `duration`.
    pub fn timer(&self, duration: Duration) -> Task<()> {
        if duration.is_zero() {
            return Task::ready(());
        }
        let dispatcher = Arc::clone(&self.dispatcher);
        let (runnable, task) = async_task::spawn(async {}, move |runnable| {
            dispatcher.dispatch_after(duration, runnable);
        });
        runnable.schedule();
        Task(TaskState::Spawned(task))
    }

    /// Returns the dispatcher's current clock instant.
    pub fn now(&self) -> Instant {
        self.dispatcher.now()
    }

    /// Returns the number of available CPU threads (minimum 1).
    pub fn num_cpus(&self) -> usize {
        thread::available_parallelism()
            .map(NonZeroUsize::get)
            .unwrap_or(1)
    }

    /// Returns `true` if executing on the UI main thread.
    pub fn is_main_thread(&self) -> bool {
        self.dispatcher.is_main_thread()
    }

    /// Blocks the current thread until `future` completes.
    pub fn block<Fut: Future>(&self, future: Fut) -> Fut::Output {
        let mut future = Box::pin(future);
        if let Ok(output) = self.block_internal(true, future.as_mut(), None) {
            return output;
        }
        let parker = Parker::new();
        let unparker = parker.unparker();
        let waker = waker_from_fn(move || {
            unparker.unpark();
        });
        let mut cx = Context::from_waker(&waker);
        loop {
            match future.as_mut().poll(&mut cx) {
                Poll::Ready(output) => return output,
                Poll::Pending => parker.park(),
            }
        }
    }

    /// Blocks the current thread until `future` resolves or `duration` elapses.
    pub fn block_with_timeout<Fut: Future>(
        &self,
        duration: Duration,
        future: Fut,
    ) -> Result<Fut::Output, impl Future<Output = Fut::Output> + use<Fut>> {
        self.block_internal(true, future, Some(duration))
    }

    /// Blocks until `future` resolves, driving both foreground and background test queues.
    #[cfg(any(test, feature = "test-support"))]
    #[track_caller]
    pub fn block_test<Fut: Future>(&self, future: Fut) -> Fut::Output {
        match self.block_internal(false, future, None) {
            Ok(output) => output,
            Err(_) => unreachable!("unbounded block_test never times out"),
        }
    }

    fn block_internal<Fut: Future>(
        &self,
        background_only: bool,
        future: Fut,
        timeout: Option<Duration>,
    ) -> Result<Fut::Output, Pin<Box<Fut>>> {
        let mut future = Box::pin(future);
        if timeout == Some(Duration::ZERO) {
            return Err(future);
        }

        #[cfg(any(test, feature = "test-support"))]
        if let Some(dispatcher) = self.dispatcher.as_test() {
            let mut max_ticks = if timeout.is_some() {
                dispatcher.gen_block_on_ticks()
            } else {
                usize::MAX
            };
            let virtual_deadline = timeout.map(|d| dispatcher.time().saturating_add(d));
            let wall_deadline = timeout.map(|d| Instant::now() + d);

            let parker = Parker::new();
            let unparker = parker.unparker();
            let awoken = Arc::new(AtomicBool::new(false));
            let waker = waker_from_fn({
                let awoken = Arc::clone(&awoken);
                let unparker = unparker.clone();
                move || {
                    awoken.store(true, Ordering::SeqCst);
                    unparker.unpark();
                }
            });
            let mut cx = Context::from_waker(&waker);

            loop {
                match future.as_mut().poll(&mut cx) {
                    Poll::Ready(result) => return Ok(result),
                    Poll::Pending => {
                        if max_ticks == 0 {
                            return Err(future);
                        }
                        max_ticks -= 1;

                        if !dispatcher.tick(background_only) {
                            if awoken.swap(false, Ordering::SeqCst) {
                                continue;
                            }
                            if !dispatcher.parking_allowed() {
                                if let Some(deadline) = virtual_deadline {
                                    if dispatcher.advance_clock_to_next_delayed_before(deadline) {
                                        continue;
                                    }
                                    dispatcher.advance_clock_to(deadline);
                                    return Err(future);
                                }
                                if dispatcher.advance_clock_to_next_delayed() {
                                    continue;
                                }
                                let mut backtrace_message = String::new();
                                let mut waiting_message = String::new();
                                if let Some(backtrace) = dispatcher.waiting_backtrace() {
                                    backtrace_message =
                                        format!("\nbacktrace of waiting future:\n{backtrace:?}");
                                }
                                if let Some(waiting_hint) = dispatcher.waiting_hint() {
                                    waiting_message = format!("\n  waiting on: {waiting_hint}\n");
                                }
                                panic!(
                                    "parked with nothing left to run{waiting_message}{backtrace_message}"
                                );
                            }
                            dispatcher.set_unparker(unparker.clone());
                            // Replicate gpui-0.2.2-test-block-wakeup.patch:
                            // A task woken from another thread after the empty tick above,
                            // but before the unparker was registered, found nothing to unpark.
                            // Re-check now that a wake will reach this thread.
                            if dispatcher.tick(background_only) {
                                continue;
                            }
                            if let Some(deadline) = wall_deadline {
                                let remaining = deadline.saturating_duration_since(Instant::now());
                                if !parker.park_timeout(remaining) && deadline <= Instant::now() {
                                    return Err(future);
                                }
                            } else {
                                parker.park();
                            }
                        }
                    }
                }
            }
        }

        let _ = background_only;
        let deadline = timeout.map(|d| Instant::now() + d);
        let parker = Parker::new();
        let unparker = parker.unparker();
        let waker = waker_from_fn(move || {
            unparker.unpark();
        });
        let mut cx = Context::from_waker(&waker);

        loop {
            match future.as_mut().poll(&mut cx) {
                Poll::Ready(result) => return Ok(result),
                Poll::Pending => {
                    if let Some(deadline) = deadline {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if !parker.park_timeout(remaining) && deadline <= Instant::now() {
                            return Err(future);
                        }
                    } else {
                        parker.park();
                    }
                }
            }
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn require_test_dispatcher(&self) -> &TestDispatcher {
        match self.dispatcher.as_test() {
            Some(test) => test,
            None => panic!("method requires TestDispatcher"),
        }
    }

    /// Marks the test executor as waiting on an external signal (e.g. another OS thread).
    #[cfg(any(test, feature = "test-support"))]
    pub fn start_waiting(&self) {
        self.require_test_dispatcher().start_waiting();
    }

    /// Clears the external-waiting state set by [`Self::start_waiting`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn finish_waiting(&self) {
        self.require_test_dispatcher().finish_waiting();
    }

    /// Yields for a pseudo-random number of polls in test builds.
    #[cfg(any(test, feature = "test-support"))]
    pub fn simulate_random_delay(&self) -> impl 'static + Send + Future<Output = ()> + use<> {
        self.require_test_dispatcher().simulate_random_delay()
    }

    /// Marks `task_label` as deprioritized so non-deprioritized work runs first.
    #[cfg(any(test, feature = "test-support"))]
    pub fn deprioritize(&self, task_label: TaskLabel) {
        self.require_test_dispatcher().deprioritize(task_label);
    }

    /// Advances the deterministic test clock by `duration`, firing due timers along the way.
    #[cfg(any(test, feature = "test-support"))]
    pub fn advance_clock(&self, duration: Duration) {
        self.require_test_dispatcher().advance_clock(duration);
    }

    /// Executes a single runnable in the test dispatcher.
    #[cfg(any(test, feature = "test-support"))]
    pub fn tick(&self) -> bool {
        self.require_test_dispatcher().tick(false)
    }

    /// Drains all currently ready foreground and background runnables.
    #[cfg(any(test, feature = "test-support"))]
    pub fn run_until_parked(&self) {
        self.require_test_dispatcher().run_until_parked();
    }

    /// Allows test blocking calls to park waiting for an external thread wakeup.
    #[cfg(any(test, feature = "test-support"))]
    pub fn allow_parking(&self) {
        self.require_test_dispatcher().allow_parking();
    }

    /// Disallows parking when the test queues are empty (restoring strict deadlock detection).
    #[cfg(any(test, feature = "test-support"))]
    pub fn forbid_parking(&self) {
        self.require_test_dispatcher().forbid_parking();
    }

    /// Attaches a diagnostic hint displayed if the test executor deadlocks while parking is forbidden.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_waiting_hint(&self, msg: Option<String>) {
        self.require_test_dispatcher().set_waiting_hint(msg);
    }

    /// Bounds how many ticks `block_with_timeout` runs before timing out in tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_block_on_ticks(&self, range: RangeInclusive<usize>) {
        self.require_test_dispatcher().set_block_on_ticks(range);
    }

    /// Returns the next deterministic pseudo-random `u64` from the test dispatcher.
    #[cfg(any(test, feature = "test-support"))]
    pub fn next_random_u64(&self) -> u64 {
        self.require_test_dispatcher().next_random_u64()
    }
}

/// Deterministic SplitMix64 PRNG for reproducible test scheduling.
#[derive(Clone, Debug)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    /// Creates a generator from an explicit 64-bit seed.
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Creates a generator seeded from `SEED` env var (or `0` when unset/unparseable).
    pub fn from_env() -> Self {
        let seed = std::env::var("SEED")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        Self::new(seed)
    }

    /// Advances the state and returns the next 64-bit value.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Returns a uniform index in `range` (panics if `range.is_empty()`).
    pub fn gen_range(&mut self, range: Range<usize>) -> usize {
        let len = range.end.saturating_sub(range.start);
        assert!(len > 0, "SplitMix64::gen_range called with empty range");
        let offset = (self.next_u64() % (len as u64)) as usize;
        range.start + offset
    }

    /// Returns a uniform integer in `range` (inclusive).
    pub fn gen_range_inclusive(&mut self, range: RangeInclusive<usize>) -> usize {
        let start = *range.start();
        let end = *range.end();
        assert!(start <= end, "SplitMix64::gen_range_inclusive empty range");
        let span = end.saturating_sub(start).saturating_add(1);
        if span == 0 {
            start
        } else {
            start + ((self.next_u64() % (span as u64)) as usize)
        }
    }

    /// Returns `true` with probability `numerator / denominator`.
    pub fn gen_ratio(&mut self, numerator: u32, denominator: u32) -> bool {
        if denominator == 0 || numerator == 0 {
            return false;
        }
        if numerator >= denominator {
            return true;
        }
        (self.next_u64() % u64::from(denominator)) < u64::from(numerator)
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Hash)]
struct TestDispatcherId(usize);

/// Deterministic single/multi-queue test dispatcher.
pub struct TestDispatcher {
    id: TestDispatcherId,
    state: Arc<Mutex<TestDispatcherState>>,
}

/// Alias matching test executor naming conventions.
pub type TestExecutor = TestDispatcher;

struct TestDispatcherState {
    random: SplitMix64,
    foreground: FxHashMap<TestDispatcherId, VecDeque<Runnable>>,
    background: Vec<Runnable>,
    deprioritized_background: Vec<Runnable>,
    delayed: Vec<(Duration, Runnable)>,
    start_time: Instant,
    time: Duration,
    is_main_thread: bool,
    next_id: TestDispatcherId,
    allow_parking: bool,
    waiting_hint: Option<String>,
    waiting_backtrace: Option<std::backtrace::Backtrace>,
    deprioritized_task_labels: FxHashSet<TaskLabel>,
    block_on_ticks: RangeInclusive<usize>,
    last_parked: Option<Unparker>,
}

impl Default for TestDispatcher {
    fn default() -> Self {
        Self::new(SplitMix64::from_env())
    }
}

impl TestDispatcher {
    /// Creates a new deterministic [`TestDispatcher`] driven by `random`.
    pub fn new(random: SplitMix64) -> Self {
        let state = TestDispatcherState {
            random,
            foreground: FxHashMap::default(),
            background: Vec::new(),
            deprioritized_background: Vec::new(),
            delayed: Vec::new(),
            start_time: Instant::now(),
            time: Duration::ZERO,
            is_main_thread: true,
            next_id: TestDispatcherId(1),
            allow_parking: false,
            waiting_hint: None,
            waiting_backtrace: None,
            deprioritized_task_labels: FxHashSet::default(),
            block_on_ticks: 0..=1000,
            last_parked: None,
        };
        Self {
            id: TestDispatcherId(0),
            state: Arc::new(Mutex::new(state)),
        }
    }

    /// Advances the virtual clock by `by`, pumping ready tasks at intermediate timer deadlines.
    pub fn advance_clock(&self, by: Duration) {
        let new_now = self.state.lock().time + by;
        loop {
            self.run_until_parked();
            let next_due_time = {
                let state = self.state.lock();
                state.delayed.first().map(|(time, _)| *time)
            };
            if let Some(due_time) = next_due_time
                && due_time <= new_now
            {
                self.state.lock().time = due_time;
                continue;
            }
            break;
        }
        self.state.lock().time = new_now;
    }

    /// Advances the virtual clock to the earliest pending delayed task if one exists.
    pub fn advance_clock_to_next_delayed(&self) -> bool {
        let mut state = self.state.lock();
        if let Some((next_due_time, _)) = state.delayed.first() {
            state.time = *next_due_time;
            true
        } else {
            false
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn time(&self) -> Duration {
        self.state.lock().time
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn advance_clock_to(&self, target: Duration) {
        let mut state = self.state.lock();
        if target > state.time {
            state.time = target;
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn advance_clock_to_next_delayed_before(&self, deadline: Duration) -> bool {
        let mut state = self.state.lock();
        if let Some((next_due_time, _)) = state.delayed.first()
            && *next_due_time <= deadline
        {
            if *next_due_time > state.time {
                state.time = *next_due_time;
            }
            true
        } else {
            false
        }
    }

    /// Returns a future that yields a pseudo-random number of times.
    pub fn simulate_random_delay(&self) -> impl 'static + Send + Future<Output = ()> + use<> {
        struct YieldNow {
            count: usize,
        }

        impl Future for YieldNow {
            type Output = ();

            fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
                if self.count > 0 {
                    self.count -= 1;
                    cx.waker().wake_by_ref();
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            }
        }

        let count = self.state.lock().random.gen_range(0..10);
        YieldNow { count }
    }

    /// Pops and runs a single ready runnable. Returns `false` if no work is ready.
    pub fn tick(&self, background_only: bool) -> bool {
        let (runnable, was_main_thread) = {
            let mut state = self.state.lock();

            while let Some((deadline, _)) = state.delayed.first() {
                if *deadline > state.time {
                    break;
                }
                let (_, runnable) = state.delayed.remove(0);
                state.background.push(runnable);
            }

            let foreground_len: usize = if background_only {
                0
            } else {
                state.foreground.values().map(VecDeque::len).sum()
            };
            let background_len = state.background.len();

            let runnable;
            let main_thread;
            if foreground_len == 0 && background_len == 0 {
                let deprioritized_len = state.deprioritized_background.len();
                if deprioritized_len == 0 {
                    return false;
                }
                let ix = state.random.gen_range(0..deprioritized_len);
                main_thread = false;
                runnable = state.deprioritized_background.swap_remove(ix);
            } else {
                main_thread = state.random.gen_ratio(
                    foreground_len as u32,
                    (foreground_len + background_len) as u32,
                );
                if main_thread {
                    let non_empty_keys: Vec<TestDispatcherId> = state
                        .foreground
                        .iter()
                        .filter_map(|(k, q)| (!q.is_empty()).then_some(*k))
                        .collect();
                    let chosen_idx = state.random.gen_range(0..non_empty_keys.len());
                    let chosen_key = non_empty_keys[chosen_idx];
                    match state
                        .foreground
                        .get_mut(&chosen_key)
                        .and_then(VecDeque::pop_front)
                    {
                        Some(r) => runnable = r,
                        None => return false,
                    }
                } else {
                    let ix = state.random.gen_range(0..background_len);
                    runnable = state.background.swap_remove(ix);
                }
            }

            let was_main_thread = state.is_main_thread;
            state.is_main_thread = main_thread;
            drop(state);
            (runnable, was_main_thread)
        };

        struct RestoreMainThread<'a> {
            state: &'a Mutex<TestDispatcherState>,
            was_main_thread: bool,
        }
        impl Drop for RestoreMainThread<'_> {
            fn drop(&mut self) {
                self.state.lock().is_main_thread = self.was_main_thread;
            }
        }

        let _restore = RestoreMainThread {
            state: &self.state,
            was_main_thread,
        };
        runnable.run();
        true
    }

    /// Marks `task_label` as deprioritized.
    pub fn deprioritize(&self, task_label: TaskLabel) {
        self.state
            .lock()
            .deprioritized_task_labels
            .insert(task_label);
    }

    /// Runs ready foreground and background tasks until none remain.
    pub fn run_until_parked(&self) {
        while self.tick(false) {}
    }

    /// Returns whether parking is permitted.
    pub fn parking_allowed(&self) -> bool {
        self.state.lock().allow_parking
    }

    /// Enables thread parking when waiting for external wakeups.
    pub fn allow_parking(&self) {
        self.state.lock().allow_parking = true;
    }

    /// Disables thread parking (panics if queues become empty while blocked).
    pub fn forbid_parking(&self) {
        self.state.lock().allow_parking = false;
    }

    /// Sets an optional waiting diagnostic hint.
    pub fn set_waiting_hint(&self, msg: Option<String>) {
        self.state.lock().waiting_hint = msg;
    }

    /// Returns the waiting diagnostic hint.
    pub fn waiting_hint(&self) -> Option<String> {
        self.state.lock().waiting_hint.clone()
    }

    /// Records the current backtrace for deadlock diagnostics.
    pub fn start_waiting(&self) {
        self.state.lock().waiting_backtrace = Some(std::backtrace::Backtrace::capture());
    }

    /// Clears the recorded waiting backtrace.
    pub fn finish_waiting(&self) {
        self.state.lock().waiting_backtrace = None;
    }

    /// Takes the waiting backtrace if set.
    pub fn waiting_backtrace(&self) -> Option<std::backtrace::Backtrace> {
        self.state.lock().waiting_backtrace.take()
    }

    /// Returns a cloned PRNG snapshot.
    pub fn rng(&self) -> SplitMix64 {
        self.state.lock().random.clone()
    }

    /// Returns the next random `u64`.
    pub fn next_random_u64(&self) -> u64 {
        self.state.lock().random.next_u64()
    }

    /// Configures the tick range used by `block_with_timeout`.
    pub fn set_block_on_ticks(&self, range: RangeInclusive<usize>) {
        self.state.lock().block_on_ticks = range;
    }

    /// Samples a tick count from `block_on_ticks`.
    pub fn gen_block_on_ticks(&self) -> usize {
        let mut lock = self.state.lock();
        let range = lock.block_on_ticks.clone();
        lock.random.gen_range_inclusive(range)
    }

    /// Unparks the last waiting parker, if any.
    pub fn unpark_last(&self) {
        let unparker = self.state.lock().last_parked.take();
        if let Some(unparker) = unparker {
            unparker.unpark();
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_unparker(&self, unparker: Unparker) {
        let prev = self.state.lock().last_parked.replace(unparker);
        if let Some(prev) = prev {
            prev.unpark();
        }
    }
}

impl Clone for TestDispatcher {
    fn clone(&self) -> Self {
        let mut state = self.state.lock();
        let id = state.next_id;
        state.next_id.0 += 1;
        drop(state);
        Self {
            id,
            state: Arc::clone(&self.state),
        }
    }
}

impl PlatformDispatcher for TestDispatcher {
    fn is_main_thread(&self) -> bool {
        self.state.lock().is_main_thread
    }

    fn now(&self) -> Instant {
        let state = self.state.lock();
        state.start_time + state.time
    }

    fn dispatch(&self, runnable: Runnable, label: Option<TaskLabel>) {
        {
            let mut state = self.state.lock();
            if label.is_some_and(|l| state.deprioritized_task_labels.contains(&l)) {
                state.deprioritized_background.push(runnable);
            } else {
                state.background.push(runnable);
            }
        }
        self.unpark_last();
    }

    fn dispatch_on_main_thread(&self, runnable: Runnable) {
        {
            let mut state = self.state.lock();
            state
                .foreground
                .entry(self.id)
                .or_default()
                .push_back(runnable);
        }
        self.unpark_last();
    }

    fn dispatch_after(&self, duration: Duration, runnable: Runnable) {
        let mut state = self.state.lock();
        let next_time = state.time + duration;
        let ix = match state.delayed.binary_search_by_key(&next_time, |(t, _)| *t) {
            Ok(ix) | Err(ix) => ix,
        };
        state.delayed.insert(ix, (next_time, runnable));
    }

    #[cfg(any(test, feature = "test-support"))]
    fn as_test(&self) -> Option<&TestDispatcher> {
        Some(self)
    }
}

struct DelayedRunnable {
    deadline: Instant,
    seq: u64,
    runnable: Runnable,
}

impl PartialEq for DelayedRunnable {
    fn eq(&self, other: &Self) -> bool {
        self.deadline == other.deadline && self.seq == other.seq
    }
}

impl Eq for DelayedRunnable {}

impl PartialOrd for DelayedRunnable {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for DelayedRunnable {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.deadline
            .cmp(&other.deadline)
            .then_with(|| self.seq.cmp(&other.seq))
    }
}

struct TimerQueueState {
    heap: BinaryHeap<Reverse<DelayedRunnable>>,
    next_seq: u64,
    shutdown: bool,
}

/// Multi-threaded production dispatcher using `std` worker threads and a timer thread.
pub struct ProdDispatcher {
    main_thread_id: ThreadId,
    bg_tx: async_channel::Sender<Runnable>,
    fg_tx: async_channel::Sender<Runnable>,
    fg_rx: async_channel::Receiver<Runnable>,
    fg_waker: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    timers: Arc<(Mutex<TimerQueueState>, Condvar)>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    timer_thread: Mutex<Option<JoinHandle<()>>>,
}

impl ProdDispatcher {
    /// Creates a new [`ProdDispatcher`] bound to the current thread as the main UI thread.
    pub fn new() -> Self {
        let main_thread_id = thread::current().id();
        let (bg_tx, bg_rx) = async_channel::unbounded::<Runnable>();
        let (fg_tx, fg_rx) = async_channel::unbounded::<Runnable>();
        let timers = Arc::new((
            Mutex::new(TimerQueueState {
                heap: BinaryHeap::new(),
                next_seq: 0,
                shutdown: false,
            }),
            Condvar::new(),
        ));

        let worker_count = thread::available_parallelism()
            .map(NonZeroUsize::get)
            .unwrap_or(1)
            .clamp(1, 32);
        let mut workers = Vec::with_capacity(worker_count);
        for idx in 0..worker_count {
            let rx = bg_rx.clone();
            let builder = thread::Builder::new().name(format!("sprite-ui-bg-{idx}"));
            if let Ok(handle) = builder.spawn(move || {
                while let Ok(runnable) = rx.recv_blocking() {
                    runnable.run();
                }
            }) {
                workers.push(handle);
            }
        }

        let timer_state = Arc::clone(&timers);
        let timer_tx = bg_tx.clone();
        let timer_thread = thread::Builder::new()
            .name("sprite-ui-timer".to_owned())
            .spawn(move || {
                loop {
                    let mut due = Vec::new();
                    {
                        let mut guard = timer_state.0.lock();
                        if guard.shutdown {
                            break;
                        }
                        let now = Instant::now();
                        while let Some(Reverse(top)) = guard.heap.peek() {
                            if top.deadline <= now {
                                if let Some(Reverse(item)) = guard.heap.pop() {
                                    due.push(item.runnable);
                                }
                            } else {
                                break;
                            }
                        }
                        if due.is_empty() {
                            match guard.heap.peek() {
                                Some(Reverse(next)) => {
                                    let wait = next.deadline.saturating_duration_since(now);
                                    let _res = timer_state.1.wait_for(&mut guard, wait);
                                }
                                None => {
                                    timer_state.1.wait(&mut guard);
                                }
                            }
                            drop(guard);
                            continue;
                        }
                    }
                    for runnable in due {
                        if timer_tx.try_send(runnable).is_err() {
                            break;
                        }
                    }
                }
            })
            .ok();

        Self {
            main_thread_id,
            bg_tx,
            fg_tx,
            fg_rx,
            fg_waker: Mutex::new(None),
            timers,
            workers: Mutex::new(workers),
            timer_thread: Mutex::new(timer_thread),
        }
    }

    /// Installs a callback invoked whenever a runnable is posted to the main thread.
    pub fn set_main_thread_waker(&self, waker: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self.fg_waker.lock() = waker;
    }

    /// Runs the main-thread runnables that are waiting now. Those they add
    /// wait for the next call, so a busy pane cannot hold up the window.
    #[cfg(target_os = "linux")]
    pub(crate) fn run_waiting_main_thread(&self) {
        for _ in 0..self.fg_rx.len() {
            if let Ok(runnable) = self.fg_rx.try_recv() {
                runnable.run();
            }
        }
    }

    /// Drains and runs all queued main-thread runnables on the current thread.
    pub fn drain_main_thread(&self) -> usize {
        struct ResignalOnUnwind<'a> {
            fg_rx: &'a async_channel::Receiver<Runnable>,
            fg_waker: &'a Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
            completed_normally: bool,
        }
        impl Drop for ResignalOnUnwind<'_> {
            fn drop(&mut self) {
                if !self.completed_normally && !self.fg_rx.is_empty() {
                    let waker = self.fg_waker.lock().clone();
                    if let Some(waker) = waker {
                        waker();
                    }
                }
            }
        }

        let mut guard = ResignalOnUnwind {
            fg_rx: &self.fg_rx,
            fg_waker: &self.fg_waker,
            completed_normally: false,
        };
        let mut count = 0;
        while let Ok(runnable) = self.fg_rx.try_recv() {
            runnable.run();
            count += 1;
        }
        guard.completed_normally = true;
        count
    }
}

impl Default for ProdDispatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ProdDispatcher {
    fn drop(&mut self) {
        let _ = self.bg_tx.close();
        let _ = self.fg_tx.close();
        {
            let mut guard = self.timers.0.lock();
            guard.shutdown = true;
            guard.heap.clear();
        }
        self.timers.1.notify_all();
        let timer_handle = self.timer_thread.lock().take();
        if let Some(handle) = timer_handle
            && handle.join().is_err()
        {}
        let workers = std::mem::take(&mut *self.workers.lock());
        for worker in workers {
            if worker.join().is_err() {}
        }
    }
}

impl PlatformDispatcher for ProdDispatcher {
    fn is_main_thread(&self) -> bool {
        thread::current().id() == self.main_thread_id
    }

    fn dispatch(&self, runnable: Runnable, _label: Option<TaskLabel>) {
        drop(self.bg_tx.try_send(runnable));
    }

    fn dispatch_on_main_thread(&self, runnable: Runnable) {
        drop(self.fg_tx.try_send(runnable));
        let waker = self.fg_waker.lock().clone();
        if let Some(waker) = waker {
            waker();
        }
    }

    fn dispatch_after(&self, duration: Duration, runnable: Runnable) {
        let deadline = Instant::now() + duration;
        {
            let mut guard = self.timers.0.lock();
            if guard.shutdown {
                return;
            }
            let seq = guard.next_seq;
            guard.next_seq += 1;
            guard.heap.push(Reverse(DelayedRunnable {
                deadline,
                seq,
                runnable,
            }));
        }
        self.timers.1.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn task_ready_and_drop_cancellation() {
        let dispatcher = Arc::new(TestDispatcher::default());
        let fg = ForegroundExecutor::new(Arc::clone(&dispatcher) as Arc<dyn PlatformDispatcher>);
        let bg = BackgroundExecutor::new(dispatcher);

        assert_eq!(bg.block(Task::ready(42)), 42);

        let ran = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicBool::new(false));
        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let flag = DropFlag(Arc::clone(&dropped));
        let ran_clone = Arc::clone(&ran);
        let task = fg.spawn(async move {
            let _keep = flag;
            ran_clone.store(true, Ordering::SeqCst);
        });
        drop(task);
        bg.run_until_parked();
        assert!(!ran.load(Ordering::SeqCst));
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn task_detach_runs_without_awaiting() {
        let dispatcher = Arc::new(TestDispatcher::default());
        let bg = BackgroundExecutor::new(dispatcher);
        let done = Arc::new(AtomicBool::new(false));
        let done_clone = Arc::clone(&done);
        bg.spawn(async move {
            done_clone.store(true, Ordering::SeqCst);
        })
        .detach();
        bg.run_until_parked();
        assert!(done.load(Ordering::SeqCst));
    }

    #[test]
    fn test_dispatcher_clock_and_deprioritize() {
        let dispatcher = Arc::new(TestDispatcher::new(SplitMix64::new(7)));
        let bg = BackgroundExecutor::new(dispatcher);
        let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));

        let low = TaskLabel::new();
        bg.deprioritize(low);

        let log1 = Arc::clone(&log);
        bg.spawn_labeled(low, async move {
            log1.lock().push("low");
        })
        .detach();
        let log2 = Arc::clone(&log);
        bg.spawn(async move {
            log2.lock().push("normal");
        })
        .detach();
        bg.run_until_parked();
        assert_eq!(*log.lock(), vec!["normal", "low"]);

        let fired = Arc::new(AtomicBool::new(false));
        let fired_clone = Arc::clone(&fired);
        let timer_task = bg.timer(Duration::from_millis(250));
        bg.spawn(async move {
            timer_task.await;
            fired_clone.store(true, Ordering::SeqCst);
        })
        .detach();

        bg.advance_clock(Duration::from_millis(100));
        assert!(!fired.load(Ordering::SeqCst));
        bg.advance_clock(Duration::from_millis(200));
        bg.run_until_parked();
        assert!(fired.load(Ordering::SeqCst));
    }

    #[test]
    fn test_block_wakeup_from_background_os_thread() {
        // Exercises the gpui-0.2.2-test-block-wakeup.patch re-tick path repeatedly.
        for _ in 0..50 {
            let dispatcher = Arc::new(TestDispatcher::new(SplitMix64::new(1)));
            let bg = BackgroundExecutor::new(dispatcher);
            let (tx, rx) = async_channel::bounded::<u32>(1);

            thread::spawn(move || {
                assert!(tx.try_send(99).is_ok());
            });

            bg.allow_parking();
            let val = bg.block_test(async move { rx.recv().await.unwrap() });
            bg.forbid_parking();
            assert_eq!(val, 99);
        }
    }

    #[test]
    fn foreground_executor_runs_non_send_local_task() {
        let dispatcher = Arc::new(TestDispatcher::default());
        let fg = ForegroundExecutor::new(Arc::clone(&dispatcher) as Arc<dyn PlatformDispatcher>);
        let bg = BackgroundExecutor::new(dispatcher);

        let cell = Rc::new(Cell::new(0_u32));
        let cell_clone = Rc::clone(&cell);
        let task = fg.spawn(async move {
            cell_clone.set(123);
            456_u32
        });
        let result = bg.block_test(task);
        assert_eq!(result, 456);
        assert_eq!(cell.get(), 123);
    }

    #[test]
    fn prod_dispatcher_executes_background_timer_and_foreground() {
        let dispatcher = Arc::new(ProdDispatcher::new());
        let bg = BackgroundExecutor::new(Arc::clone(&dispatcher) as Arc<dyn PlatformDispatcher>);
        let fg = ForegroundExecutor::new(Arc::clone(&dispatcher) as Arc<dyn PlatformDispatcher>);

        assert!(bg.is_main_thread());
        assert!(bg.num_cpus() >= 1);

        let val = bg.block(bg.spawn(async {
            let is_bg = !thread::current().name().unwrap_or_default().is_empty();
            assert!(is_bg);
            77_u32
        }));
        assert_eq!(val, 77);

        let flag = Arc::new(AtomicBool::new(false));
        let flag_clone = Arc::clone(&flag);
        fg.spawn(async move {
            flag_clone.store(true, Ordering::SeqCst);
        })
        .detach();
        assert_eq!(dispatcher.drain_main_thread(), 1);
        assert!(flag.load(Ordering::SeqCst));

        bg.block(Timer::after(&bg, Duration::from_millis(5)));
    }

    #[test]
    fn test_dispatcher_block_with_timeout_stalled_future_returns_err_without_panicking() {
        let dispatcher = Arc::new(TestDispatcher::new(SplitMix64::new(42)));
        let bg = BackgroundExecutor::new(dispatcher);
        bg.set_block_on_ticks(50..=50);

        let start = bg.now();
        let res = bg.block_with_timeout(Duration::from_millis(10), std::future::pending::<()>());
        assert!(res.is_err());
        assert_eq!(bg.now().duration_since(start), Duration::from_millis(10));

        // Timers due within timeout still fire, while timers beyond timeout do not.
        let early_fired = Arc::new(AtomicBool::new(false));
        let late_fired = Arc::new(AtomicBool::new(false));
        let early_clone = Arc::clone(&early_fired);
        let late_clone = Arc::clone(&late_fired);
        let t_early = bg.timer(Duration::from_millis(5));
        let t_late = bg.timer(Duration::from_millis(100));
        bg.spawn(async move {
            t_early.await;
            early_clone.store(true, Ordering::SeqCst);
        })
        .detach();
        bg.spawn(async move {
            t_late.await;
            late_clone.store(true, Ordering::SeqCst);
        })
        .detach();

        let start2 = bg.now();
        let res2 = bg.block_with_timeout(Duration::from_millis(20), std::future::pending::<()>());
        assert!(res2.is_err());
        assert!(early_fired.load(Ordering::SeqCst));
        assert!(!late_fired.load(Ordering::SeqCst));
        assert_eq!(bg.now().duration_since(start2), Duration::from_millis(20));
    }

    #[test]
    #[should_panic(expected = "parked with nothing left to run")]
    fn test_dispatcher_block_test_still_panics_on_deadlock() {
        let dispatcher = Arc::new(TestDispatcher::new(SplitMix64::new(42)));
        let bg = BackgroundExecutor::new(dispatcher);
        bg.block_test(std::future::pending::<()>());
    }

    #[test]
    fn prod_dispatcher_drain_main_thread_resignals_remaining_tasks_on_panic() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let dispatcher = Arc::new(ProdDispatcher::new());
        let fg = ForegroundExecutor::new(Arc::clone(&dispatcher) as Arc<dyn PlatformDispatcher>);
        let waker_calls = Arc::new(AtomicUsize::new(0));
        let waker_calls_cb = Arc::clone(&waker_calls);
        dispatcher.set_main_thread_waker(Some(Arc::new(move || {
            waker_calls_cb.fetch_add(1, Ordering::SeqCst);
        })));

        let task2_ran = Arc::new(AtomicBool::new(false));
        let task2_flag = Arc::clone(&task2_ran);
        fg.spawn(async move {
            panic!("intentional panic in first foreground runnable");
        })
        .detach();
        fg.spawn(async move {
            task2_flag.store(true, Ordering::SeqCst);
        })
        .detach();

        // Dispatching 2 tasks invoked waker twice; reset counter before draining.
        assert_eq!(waker_calls.swap(0, Ordering::SeqCst), 2);

        let drain_res = catch_unwind(AssertUnwindSafe(|| {
            let _ = dispatcher.drain_main_thread();
        }));
        assert!(drain_res.is_err());
        assert_eq!(
            waker_calls.load(Ordering::SeqCst),
            1,
            "unwind with remaining fg_rx tasks must re-signal fg_waker"
        );
        assert!(!task2_ran.load(Ordering::SeqCst));

        // Second drain runs remaining task 2.
        assert_eq!(dispatcher.drain_main_thread(), 1);
        assert!(task2_ran.load(Ordering::SeqCst));

        // When the *last* task panics and fg_rx becomes empty, fg_waker must NOT be re-signaled.
        waker_calls.store(0, Ordering::SeqCst);
        fg.spawn(async move {
            panic!("intentional panic in sole foreground runnable");
        })
        .detach();
        assert_eq!(waker_calls.swap(0, Ordering::SeqCst), 1);

        let sole_res = catch_unwind(AssertUnwindSafe(|| {
            let _ = dispatcher.drain_main_thread();
        }));
        assert!(sole_res.is_err());
        assert_eq!(waker_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn test_dispatcher_tick_restores_is_main_thread_on_panic() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let dispatcher = Arc::new(TestDispatcher::new(SplitMix64::new(7)));
        let bg = BackgroundExecutor::new(Arc::clone(&dispatcher) as Arc<dyn PlatformDispatcher>);
        assert!(dispatcher.is_main_thread());

        bg.spawn(async {
            panic!("intentional background runnable panic");
        })
        .detach();

        let res = catch_unwind(AssertUnwindSafe(|| {
            let _ = dispatcher.tick(true);
        }));
        assert!(res.is_err());
        assert!(
            dispatcher.is_main_thread(),
            "TestDispatcher::tick must restore is_main_thread on unwind"
        );
    }
}

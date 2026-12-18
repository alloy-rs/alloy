//! The subset of `tokio::time` that Alloy uses, implemented on the JavaScript
//! `setTimeout` and `performance.now` for browser WASM. Other targets use Tokio.

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub(crate) use std::time::Instant;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
pub use browser::*;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
mod browser {
    use futures::future::poll_fn;
    use parking_lot::Mutex;
    use pin_project::pin_project;
    use std::{
        cell::RefCell,
        collections::HashMap,
        fmt,
        future::Future,
        ops::{Add, AddAssign, Sub, SubAssign},
        pin::Pin,
        sync::{
            atomic::{AtomicBool, AtomicU64, Ordering},
            Arc,
        },
        task::{Context, Poll, Waker},
        time::Duration,
    };
    use wasm_bindgen::{closure::Closure, prelude::wasm_bindgen, JsValue};

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_name = setTimeout)]
        fn set_timeout(handler: &Closure<dyn FnMut()>, millis: i32) -> JsValue;

        #[wasm_bindgen(js_name = clearTimeout)]
        fn clear_timeout(handle: &JsValue);

        #[wasm_bindgen(js_namespace = performance, js_name = now)]
        fn performance_now() -> f64;
    }

    /// A monotonic clock reading.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct Instant(Duration);

    impl Instant {
        const MAX: Self = Self(Duration::MAX);

        /// See [`std::time::Instant::now`].
        pub fn now() -> Self {
            Self(Duration::from_secs_f64(performance_now().max(0.0) / 1000.0))
        }

        /// See [`std::time::Instant::saturating_duration_since`].
        pub const fn saturating_duration_since(&self, earlier: Self) -> Duration {
            self.0.saturating_sub(earlier.0)
        }

        /// See [`std::time::Instant::duration_since`].
        pub const fn duration_since(&self, earlier: Self) -> Duration {
            self.saturating_duration_since(earlier)
        }

        /// See [`std::time::Instant::checked_duration_since`].
        pub const fn checked_duration_since(&self, earlier: Self) -> Option<Duration> {
            self.0.checked_sub(earlier.0)
        }

        /// See [`std::time::Instant::elapsed`].
        pub fn elapsed(&self) -> Duration {
            Self::now().saturating_duration_since(*self)
        }

        /// See [`std::time::Instant::checked_add`].
        pub fn checked_add(&self, duration: Duration) -> Option<Self> {
            self.0.checked_add(duration).map(Self)
        }

        /// See [`std::time::Instant::checked_sub`].
        pub fn checked_sub(&self, duration: Duration) -> Option<Self> {
            self.0.checked_sub(duration).map(Self)
        }
    }

    impl Add<Duration> for Instant {
        type Output = Self;

        fn add(self, rhs: Duration) -> Self {
            self.checked_add(rhs).expect("overflow when adding duration to instant")
        }
    }

    impl AddAssign<Duration> for Instant {
        fn add_assign(&mut self, rhs: Duration) {
            *self = *self + rhs;
        }
    }

    impl Sub<Duration> for Instant {
        type Output = Self;

        fn sub(self, rhs: Duration) -> Self {
            self.checked_sub(rhs).expect("overflow when subtracting duration from instant")
        }
    }

    impl SubAssign<Duration> for Instant {
        fn sub_assign(&mut self, rhs: Duration) {
            *self = *self - rhs;
        }
    }

    impl Sub for Instant {
        type Output = Duration;

        fn sub(self, rhs: Self) -> Duration {
            self.saturating_duration_since(rhs)
        }
    }

    #[derive(Default)]
    struct Shared {
        fired: AtomicBool,
        waker: Mutex<Option<Waker>>,
    }

    type ArmedTimer = (Closure<dyn FnMut()>, JsValue);

    /// Process-wide, so a timer dropped on another thread cannot clear an unrelated one.
    static NEXT_TIMER_ID: AtomicU64 = AtomicU64::new(0);

    thread_local! {
        /// Armed callbacks live here rather than in `Sleep`, which keeps `Sleep` `Send`.
        static TIMERS: RefCell<HashMap<u64, ArmedTimer>> = RefCell::default();
    }

    /// An armed JS timer; dropping it clears the timeout and frees its callback.
    struct Timer {
        id: u64,
        shared: Arc<Shared>,
    }

    impl Timer {
        fn arm(delay: Duration) -> Self {
            let shared = Arc::<Shared>::default();
            let callback = {
                let shared = shared.clone();
                Closure::<dyn FnMut()>::new(move || {
                    shared.fired.store(true, Ordering::Release);
                    let waker = shared.waker.lock().take();
                    if let Some(waker) = waker {
                        waker.wake();
                    }
                })
            };
            // Round up so the timer never fires early; `setTimeout` treats delays above
            // `i32::MAX` ms as zero, so longer sleeps re-arm.
            let millis =
                delay.as_millis() + u128::from(!delay.subsec_nanos().is_multiple_of(1_000_000));
            let handle = set_timeout(&callback, millis.min(i32::MAX as u128) as i32);
            let id = NEXT_TIMER_ID.fetch_add(1, Ordering::Relaxed);
            TIMERS.with_borrow_mut(|timers| timers.insert(id, (callback, handle)));
            Self { id, shared }
        }
    }

    impl Drop for Timer {
        fn drop(&mut self) {
            let _ = TIMERS.try_with(|timers| {
                if let Some((_, handle)) = timers.borrow_mut().remove(&self.id) {
                    clear_timeout(&handle);
                }
            });
        }
    }

    /// See [`tokio::time::Sleep`](https://docs.rs/tokio/latest/tokio/time/struct.Sleep.html).
    pub struct Sleep {
        deadline: Instant,
        timer: Option<Timer>,
    }

    impl fmt::Debug for Sleep {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("Sleep").field("deadline", &self.deadline).finish_non_exhaustive()
        }
    }

    /// See [`tokio::time::sleep`](https://docs.rs/tokio/latest/tokio/time/fn.sleep.html).
    pub fn sleep(duration: Duration) -> Sleep {
        sleep_until(Instant::now().checked_add(duration).unwrap_or(Instant::MAX))
    }

    /// See [`tokio::time::sleep_until`](https://docs.rs/tokio/latest/tokio/time/fn.sleep_until.html).
    pub const fn sleep_until(deadline: Instant) -> Sleep {
        Sleep { deadline, timer: None }
    }

    impl Sleep {
        /// Returns the instant at which this future completes.
        pub const fn deadline(&self) -> Instant {
            self.deadline
        }
    }

    impl Future for Sleep {
        type Output = ();

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
            let this = self.get_mut();
            loop {
                let remaining = this.deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    this.timer = None;
                    return Poll::Ready(());
                }
                // A fired timer before the deadline ended a chunk or fired early: re-arm.
                let timer = match this.timer.take() {
                    Some(timer) if !timer.shared.fired.load(Ordering::Acquire) => timer,
                    _ => Timer::arm(remaining),
                };
                *timer.shared.waker.lock() = Some(cx.waker().clone());
                let fired = timer.shared.fired.load(Ordering::Acquire);
                this.timer = Some(timer);
                if !fired {
                    return Poll::Pending;
                }
            }
        }
    }

    /// Error returned when a [`Timeout`] expires.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Elapsed(());

    impl fmt::Display for Elapsed {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("deadline has elapsed")
        }
    }

    impl std::error::Error for Elapsed {}

    impl From<Elapsed> for std::io::Error {
        fn from(_: Elapsed) -> Self {
            std::io::ErrorKind::TimedOut.into()
        }
    }

    /// See [`tokio::time::Timeout`](https://docs.rs/tokio/latest/tokio/time/struct.Timeout.html).
    #[pin_project]
    #[derive(Debug)]
    pub struct Timeout<F> {
        #[pin]
        future: F,
        delay: Sleep,
    }

    /// See [`tokio::time::timeout`](https://docs.rs/tokio/latest/tokio/time/fn.timeout.html).
    pub fn timeout<F: Future>(duration: Duration, future: F) -> Timeout<F> {
        Timeout { future, delay: sleep(duration) }
    }

    impl<F> Timeout<F> {
        /// Returns a reference to the wrapped future.
        pub const fn get_ref(&self) -> &F {
            &self.future
        }

        /// Returns a mutable reference to the wrapped future.
        pub const fn get_mut(&mut self) -> &mut F {
            &mut self.future
        }

        /// Returns the wrapped future.
        pub fn into_inner(self) -> F {
            self.future
        }
    }

    impl<F: Future> Future for Timeout<F> {
        type Output = Result<F::Output, Elapsed>;

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            let this = self.project();
            if let Poll::Ready(value) = this.future.poll(cx) {
                return Poll::Ready(Ok(value));
            }
            Pin::new(this.delay).poll(cx).map(|()| Err(Elapsed(())))
        }
    }

    /// See [`tokio::time::Interval`](https://docs.rs/tokio/latest/tokio/time/struct.Interval.html),
    /// with the default burst behavior for missed ticks.
    #[derive(Debug)]
    pub struct Interval {
        delay: Sleep,
        period: Duration,
    }

    /// See [`tokio::time::interval`](https://docs.rs/tokio/latest/tokio/time/fn.interval.html).
    pub fn interval(period: Duration) -> Interval {
        interval_at(Instant::now(), period)
    }

    /// See [`tokio::time::interval_at`](https://docs.rs/tokio/latest/tokio/time/fn.interval_at.html).
    pub fn interval_at(start: Instant, period: Duration) -> Interval {
        assert!(!period.is_zero(), "`period` must be non-zero.");
        Interval { delay: sleep_until(start), period }
    }

    impl Interval {
        /// Waits for the next tick.
        pub async fn tick(&mut self) -> Instant {
            poll_fn(|cx| self.poll_tick(cx)).await
        }

        /// Polls for the next tick.
        pub fn poll_tick(&mut self, cx: &mut Context<'_>) -> Poll<Instant> {
            futures::ready!(Pin::new(&mut self.delay).poll(cx));
            let deadline = self.delay.deadline;
            self.delay = sleep_until(deadline.checked_add(self.period).unwrap_or(Instant::MAX));
            Poll::Ready(deadline)
        }

        /// Returns the period of the interval.
        pub const fn period(&self) -> Duration {
            self.period
        }
    }
}

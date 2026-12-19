//! Browser timer tests on a real JavaScript event loop.

#![cfg(all(target_family = "wasm", target_os = "unknown"))]

use alloy_transport::time::{
    interval, interval_at, sleep, sleep_until, timeout, Instant, Sleep, Timeout,
};
use futures::{
    future::{pending, ready, select, Either},
    FutureExt,
};
use std::time::Duration;
use wasm_bindgen_test::wasm_bindgen_test;

/// Resolves after `duration` through the JS `setTimeout`, independently of the timers under test,
/// so a stalled timer fails the test instead of letting the runner exit without reporting it.
fn js_deadline(duration: Duration) -> wasm_bindgen_futures::JsFuture {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        let set_timeout: js_sys::Function =
            js_sys::Reflect::get(&js_sys::global(), &"setTimeout".into()).unwrap().into();
        set_timeout
            .call2(
                &wasm_bindgen::JsValue::UNDEFINED,
                &resolve,
                &(duration.as_millis() as f64).into(),
            )
            .unwrap();
    });
    wasm_bindgen_futures::JsFuture::from(promise)
}

#[wasm_bindgen_test]
async fn sleep_and_timeout() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Sleep>();
    assert_send_sync::<Timeout<std::future::Ready<()>>>();

    let start = Instant::now();
    sleep(Duration::from_millis(20)).await;
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_millis(20) && elapsed < Duration::from_millis(500));
    sleep_until(start).await;

    // Sleeps end strictly after their deadline. The browser clock is coarse, so a caller that
    // re-sleeps until a deadline equal to `now` must yield instead of completing in place.
    for _ in 0..100 {
        let deadline = Instant::now();
        sleep_until(deadline).await;
        assert!(Instant::now() > deadline);
    }

    assert_eq!(timeout(Duration::ZERO, ready(42)).await.unwrap(), 42);
    assert!(timeout(Duration::from_millis(5), pending::<()>()).await.is_err());
    assert_eq!(timeout(Duration::from_secs(1), async { 7 }).await.unwrap(), 7);

    // Delays beyond `setTimeout`'s `i32::MAX` ms must neither overflow nor fire early.
    let mut year = Box::pin(sleep(Duration::from_secs(60 * 60 * 24 * 365)));
    let mut max = Box::pin(sleep(Duration::MAX));
    assert!((&mut year).now_or_never().is_none() && (&mut max).now_or_never().is_none());
    sleep(Duration::from_millis(5)).await;
    assert!((&mut year).now_or_never().is_none() && (&mut max).now_or_never().is_none());
}

#[wasm_bindgen_test]
async fn interval_schedule() {
    let period = Duration::from_millis(10);
    let start = Instant::now();
    interval(period).tick().await;
    assert!(start.elapsed() < period);

    let start = Instant::now() + period;
    let mut delayed = interval_at(start, period);
    assert!(delayed.tick().now_or_never().is_none());
    assert_eq!(delayed.tick().await, start);
    assert_eq!(delayed.tick().await, start + period);

    // Missed ticks fire back to back.
    let mut late = interval(period);
    sleep(5 * period).await;
    for _ in 0..5 {
        assert!(late.tick().now_or_never().is_some());
    }
}

#[wasm_bindgen_test]
async fn cancelled_timers_do_not_stall_others() {
    for _ in 0..10_000 {
        let mut t = Box::pin(timeout(Duration::from_secs(30), pending::<()>()));
        assert!((&mut t).now_or_never().is_none());
    }

    // Short timers must keep firing while a long one is pending.
    let mut long = Box::pin(sleep(Duration::from_secs(50)));
    assert!((&mut long).now_or_never().is_none());
    let short = Box::pin(async {
        for _ in 0..50 {
            sleep(Duration::from_millis(5)).await;
            assert!(timeout(Duration::from_millis(5), pending::<()>()).await.is_err());
            assert_eq!(timeout(Duration::from_secs(30), ready(1)).await.unwrap(), 1);
        }
    });
    if let Either::Right(_) = select(short, js_deadline(Duration::from_secs(10))).await {
        panic!("short timers stalled while a long one was pending");
    }
    assert!((&mut long).now_or_never().is_none());
}

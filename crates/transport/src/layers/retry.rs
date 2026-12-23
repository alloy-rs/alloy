use crate::{
    error::{RpcErrorExt, TransportError, TransportErrorKind},
    TransportFut,
};
use alloy_json_rpc::{RequestPacket, ResponsePacket};
use core::fmt;
use std::{
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc,
    },
    task::{Context, Poll},
    time::Duration,
};
use tower::{Layer, Service, ServiceExt};
use tracing::trace;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
use crate::time::sleep;

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use tokio::time::sleep;

/// The default average cost of a request in Compute Units (CU).
const DEFAULT_AVG_COST: u64 = 20u64;

/// A Transport Layer that is responsible for retrying requests based on the
/// error type. See [`TransportError`].
///
/// A retry re-sends the complete [`RequestPacket`], including every member of
/// a batch. See [`RetryBackoffService`] for replay-safety details.
#[derive(Debug, Clone)]
pub struct RetryBackoffLayer<P: RetryPolicy = RateLimitRetryPolicy> {
    /// The maximum number of retries for rate limit errors.
    max_rate_limit_retries: u32,
    /// The initial backoff in milliseconds.
    initial_backoff: u64,
    /// The number of Compute Units per second for this provider.
    compute_units_per_second: u64,
    /// The average cost of a request. Defaults to [DEFAULT_AVG_COST].
    avg_cost: u64,
    /// The [RetryPolicy] to use. Defaults to [RateLimitRetryPolicy].
    policy: P,
}

impl RetryBackoffLayer {
    /// Creates a new retry layer with the given parameters and the default [RateLimitRetryPolicy].
    ///
    /// `max_rate_limit_retries` is the number of attempts after the initial
    /// request. `initial_backoff` is a fixed base component in milliseconds unless the retry
    /// policy supplies a hint; a compute-budget queue offset can add to the actual delay. It is not
    /// an exponential base.
    pub const fn new(
        max_rate_limit_retries: u32,
        initial_backoff: u64,
        compute_units_per_second: u64,
    ) -> Self {
        Self::new_with_policy(
            max_rate_limit_retries,
            initial_backoff,
            compute_units_per_second,
            RateLimitRetryPolicy,
        )
    }

    /// Sets the average Compute Unit (CU) cost per request. Defaults to `20` CU.
    ///
    /// A value of `0` is treated as `1` when computing the compute-budget backoff, so that
    /// the calculation can never divide by zero. Pass the actual average cost of the
    /// requests sent through this layer whenever it is known.
    ///
    /// Based on Alchemy’s published Compute Unit (CU) table, most frequently used
    /// JSON-RPC methods fall within the `10–20` CU range, with only a small number
    /// of higher-cost outliers (such as log queries or transaction submissions).
    /// Consequently, an average cost of `20` CU per request serves as a practical
    /// and representative estimate for typical EVM workloads
    ///
    /// Alchemy also uses this `20` CU figure when expressing throughput in
    /// requests per second. For example, the free tier maps `500 CU/s` to
    /// approximately `25 req/s` under this average, which aligns with the `20` CU.
    ///
    /// References:
    /// - <https://www.alchemy.com/docs/reference/compute-unit-costs#evm-standard-json-rpc-methods>
    /// - <https://www.alchemy.com/pricing#table-products>
    pub const fn with_avg_unit_cost(mut self, avg_cost: u64) -> Self {
        self.avg_cost = avg_cost;
        self
    }
}

impl<P: RetryPolicy> RetryBackoffLayer<P> {
    /// Creates a new retry layer with the given parameters and [RetryPolicy].
    pub const fn new_with_policy(
        max_rate_limit_retries: u32,
        initial_backoff: u64,
        compute_units_per_second: u64,
        policy: P,
    ) -> Self {
        Self {
            max_rate_limit_retries,
            initial_backoff,
            compute_units_per_second,
            policy,
            avg_cost: DEFAULT_AVG_COST,
        }
    }
}

/// [RateLimitRetryPolicy] implements [RetryPolicy] to determine whether to retry depending on the
/// err.
#[derive(Debug, Copy, Clone, Default)]
#[non_exhaustive]
pub struct RateLimitRetryPolicy;

impl RateLimitRetryPolicy {
    /// Creates a new [`RetryPolicy`] that in addition to this policy respects the given closure
    /// function for detecting if an error should be retried.
    pub fn or<F>(self, f: F) -> OrRetryPolicyFn<Self>
    where
        F: Fn(&TransportError) -> bool + Send + Sync + 'static,
    {
        OrRetryPolicyFn::new(self, f)
    }
}

/// [RetryPolicy] defines logic for which [TransportError] instances should
/// the client retry the request and try to recover from.
pub trait RetryPolicy: Send + Sync + std::fmt::Debug {
    /// Whether to retry the request based on the given `error`
    fn should_retry(&self, error: &TransportError) -> bool;

    /// Providers may include the `backoff` in the error response directly.
    fn backoff_hint(&self, error: &TransportError) -> Option<std::time::Duration>;

    /// Provides a backoff hint for the retry that is about to be attempted.
    ///
    /// `num_retries` is the one-based retry number. The default implementation preserves the
    /// behavior of policies that do not need the retry count.
    fn backoff_hint_with_retry_count(
        &self,
        error: &TransportError,
        num_retries: u32,
    ) -> Option<std::time::Duration> {
        let _ = num_retries;
        self.backoff_hint(error)
    }
}

impl RetryPolicy for RateLimitRetryPolicy {
    fn should_retry(&self, error: &TransportError) -> bool {
        error.is_retryable()
    }

    /// Provides a backoff hint if the error response contains it
    fn backoff_hint(&self, error: &TransportError) -> Option<std::time::Duration> {
        error.backoff_hint()
    }
}

/// A [`RetryPolicy`] that supports an additional closure for deciding if an error should be
/// retried.
#[derive(Clone)]
pub struct OrRetryPolicyFn<P = RateLimitRetryPolicy> {
    inner: Arc<dyn Fn(&TransportError) -> bool + Send + Sync>,
    base: P,
}

impl<P> OrRetryPolicyFn<P> {
    /// Creates a new instance with the given base policy and the given closure
    pub fn new<F>(base: P, or: F) -> Self
    where
        F: Fn(&TransportError) -> bool + Send + Sync + 'static,
    {
        Self { inner: Arc::new(or), base }
    }
}

impl<P: RetryPolicy> RetryPolicy for OrRetryPolicyFn<P> {
    fn should_retry(&self, error: &TransportError) -> bool {
        self.inner.as_ref()(error) || self.base.should_retry(error)
    }

    fn backoff_hint(&self, error: &TransportError) -> Option<Duration> {
        self.base.backoff_hint(error)
    }

    fn backoff_hint_with_retry_count(
        &self,
        error: &TransportError,
        num_retries: u32,
    ) -> Option<Duration> {
        self.base.backoff_hint_with_retry_count(error, num_retries)
    }
}

impl<P: fmt::Debug> fmt::Debug for OrRetryPolicyFn<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OrRetryPolicyFn")
            .field("base", &self.base)
            .field("inner", &"{{..}}")
            .finish_non_exhaustive()
    }
}

impl<S, P: RetryPolicy + Clone> Layer<S> for RetryBackoffLayer<P> {
    type Service = RetryBackoffService<S, P>;

    fn layer(&self, inner: S) -> Self::Service {
        RetryBackoffService {
            inner,
            policy: self.policy.clone(),
            max_rate_limit_retries: self.max_rate_limit_retries,
            initial_backoff: self.initial_backoff,
            compute_units_per_second: self.compute_units_per_second,
            requests_enqueued: Arc::new(AtomicU32::new(0)),
            avg_cost: self.avg_cost,
        }
    }
}

/// A Tower Service used by the RetryBackoffLayer that is responsible for retrying requests based
/// on the error type. See [TransportError] and [RateLimitRetryPolicy].
///
/// # Replay safety
///
/// Each retry sends the complete [`RequestPacket`] again with the same IDs.
/// When the policy retries a batch response, successful members are replayed
/// along with the failed member. Only the first error in response order decides
/// whether a batch is retried; later retryable errors are ignored when an
/// earlier error is not retryable. The remote server may also have processed a
/// request whose response was lost. Use this service only for operations that
/// are safe to execute more than once, or route non-idempotent methods around
/// this layer.
///
/// When retries are exhausted, the returned custom error retains the last
/// [`TransportError`] as its [`std::error::Error::source`].
#[derive(Debug, Clone)]
pub struct RetryBackoffService<S, P: RetryPolicy = RateLimitRetryPolicy> {
    /// The inner service
    inner: S,
    /// The [RetryPolicy] to use.
    policy: P,
    /// The maximum number of retries for rate limit errors
    max_rate_limit_retries: u32,
    /// The initial backoff in milliseconds
    initial_backoff: u64,
    /// The number of compute units per second for this service
    compute_units_per_second: u64,
    /// The number of requests currently enqueued
    requests_enqueued: Arc<AtomicU32>,
    /// The average cost of a request.
    avg_cost: u64,
}

impl<S, P: RetryPolicy> RetryBackoffService<S, P> {
    const fn initial_backoff(&self) -> Duration {
        Duration::from_millis(self.initial_backoff)
    }
}

/// Drop guard that releases the queued-request count even if the retry future is cancelled.
#[derive(Debug)]
struct QueuedRequest {
    requests_enqueued: Arc<AtomicU32>,
}

impl QueuedRequest {
    fn new(requests_enqueued: Arc<AtomicU32>) -> (Self, u64) {
        let ahead_in_queue = requests_enqueued.fetch_add(1, Ordering::SeqCst) as u64;
        (Self { requests_enqueued }, ahead_in_queue)
    }
}

impl Drop for QueuedRequest {
    fn drop(&mut self) {
        self.requests_enqueued.fetch_sub(1, Ordering::SeqCst);
    }
}

impl<S, P> Service<RequestPacket> for RetryBackoffService<S, P>
where
    S: Service<RequestPacket, Future = TransportFut<'static>, Error = TransportError>
        + Send
        + 'static
        + Clone,
    P: RetryPolicy + Clone + 'static,
{
    type Response = ResponsePacket;
    type Error = TransportError;
    type Future = TransportFut<'static>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        // Our middleware doesn't care about backpressure, so it's ready as long
        // as the inner service is ready.
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: RequestPacket) -> Self::Future {
        let inner = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, inner);
        let policy = self.policy.clone();
        let max_rate_limit_retries = self.max_rate_limit_retries;
        let initial_backoff = self.initial_backoff();
        let compute_units_per_second = self.compute_units_per_second;
        let requests_enqueued = self.requests_enqueued.clone();
        let avg_cost = self.avg_cost;
        Box::pin(async move {
            let (_queued_request, ahead_in_queue) = QueuedRequest::new(requests_enqueued.clone());
            let mut rate_limit_retry_number: u32 = 0;
            loop {
                let res = inner.call(request.clone()).await;

                let (err, packet) = match res {
                    Ok(res) => match res.as_error() {
                        Some(e) => (TransportError::ErrorResp(e.clone()), Some(res)),
                        None => return Ok(res),
                    },
                    Err(e) => (e, None),
                };

                let should_retry = policy.should_retry(&err);
                if should_retry {
                    rate_limit_retry_number += 1;
                    if rate_limit_retry_number > max_rate_limit_retries {
                        return Err(TransportErrorKind::custom(RetryError(err)));
                    }
                    trace!(%err, "retrying request");

                    let current_queued_reqs = requests_enqueued.load(Ordering::SeqCst) as u64;

                    // use the backoff requested by the error, or fall back to the initial backoff
                    let backoff_hint =
                        policy.backoff_hint_with_retry_count(&err, rate_limit_retry_number);
                    let next_backoff = backoff_hint.unwrap_or(initial_backoff);

                    let seconds_to_wait_for_compute_budget = compute_unit_offset_in_secs(
                        avg_cost,
                        compute_units_per_second,
                        current_queued_reqs,
                        ahead_in_queue,
                    );
                    let total_backoff = next_backoff.saturating_add(
                        std::time::Duration::from_secs(seconds_to_wait_for_compute_budget),
                    );

                    trace!(
                        total_backoff_millis = total_backoff.as_millis(),
                        budget_backoff_millis = seconds_to_wait_for_compute_budget * 1000,
                        default_backoff_millis = next_backoff.as_millis(),
                        backoff_hint_millis = backoff_hint.map(|d| d.as_millis()),
                        "(all in ms) backing off due to rate limit"
                    );

                    sleep(total_backoff).await;

                    // The caller's `poll_ready` only covers the first attempt. A service that
                    // fails to become ready must be discarded, so its error is not retried.
                    inner.ready().await?;
                } else {
                    // An error payload is returned as received, so the other responses of a
                    // batch still reach their callers.
                    return packet.ok_or(err);
                }
            }
        })
    }
}

/// Retains the structured failure when the retry budget is exhausted.
#[derive(Debug, thiserror::Error)]
#[error("Max retries exceeded {0}")]
struct RetryError(#[source] TransportError);

/// Calculates an offset in seconds by taking into account the number of currently queued requests,
/// number of requests that were ahead in the queue when the request was first issued, the average
/// cost a weighted request (heuristic), and the number of available compute units per seconds.
///
/// Returns the number of seconds (the unit the remote endpoint measures compute budget) a request
/// is supposed to wait to not get rate limited. The budget per second is
/// `compute_units_per_second`, assuming an average cost of `avg_cost` this allows (in theory)
/// `compute_units_per_second / avg_cost` requests per seconds without getting rate limited.
/// An `avg_cost` of `0` is treated as `1`, so this never divides by zero.
/// By taking into account the number of concurrent request and the position in queue when the
/// request was first issued and determine the number of seconds a request is supposed to wait, if
/// at all
fn compute_unit_offset_in_secs(
    avg_cost: u64,
    compute_units_per_second: u64,
    current_queued_requests: u64,
    ahead_in_queue: u64,
) -> u64 {
    // `avg_cost` is user-configurable and may be `0`. `saturating_div` only saturates the
    // overflow case, it still panics on a zero divisor, so clamp the divisor to `1`.
    let request_capacity_per_second =
        compute_units_per_second.saturating_div(avg_cost.max(1)).max(1);
    if current_queued_requests > request_capacity_per_second {
        current_queued_requests.min(ahead_in_queue).saturating_div(request_capacity_per_second)
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower::limit::ConcurrencyLimit;

    #[tokio::test]
    async fn backoff_hint_receives_retry_number() {
        #[derive(Clone, Debug)]
        struct RecordingPolicy(Arc<std::sync::Mutex<Vec<u32>>>);

        impl RetryPolicy for RecordingPolicy {
            fn should_retry(&self, _error: &TransportError) -> bool {
                true
            }

            fn backoff_hint(&self, _error: &TransportError) -> Option<Duration> {
                None
            }

            fn backoff_hint_with_retry_count(
                &self,
                _error: &TransportError,
                num_retries: u32,
            ) -> Option<Duration> {
                self.0.lock().unwrap().push(num_retries);
                Some(Duration::ZERO)
            }
        }

        let retry_numbers = Arc::new(std::sync::Mutex::new(Vec::new()));
        let policy = OrRetryPolicyFn::new(RecordingPolicy(retry_numbers.clone()), |_| false);
        let failing_service = tower::service_fn(|_| -> TransportFut<'static> {
            Box::pin(async { Err(TransportErrorKind::custom_str("test error")) })
        });
        let mut service =
            RetryBackoffLayer::new_with_policy(3, 0, u64::MAX, policy).layer(failing_service);
        let request = RequestPacket::Single(
            alloy_json_rpc::Request::new("test", alloy_json_rpc::Id::Number(1), ())
                .serialize()
                .unwrap(),
        );

        assert!(service.call(request).await.is_err());
        assert_eq!(*retry_numbers.lock().unwrap(), [1, 2, 3]);
    }

    #[tokio::test]
    async fn backoff_hint_without_retry_count_remains_compatible() {
        #[derive(Clone, Debug)]
        struct LegacyPolicy(Arc<AtomicU32>);

        impl RetryPolicy for LegacyPolicy {
            fn should_retry(&self, _error: &TransportError) -> bool {
                true
            }

            fn backoff_hint(&self, _error: &TransportError) -> Option<Duration> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Some(Duration::ZERO)
            }
        }

        let backoff_hint_calls = Arc::new(AtomicU32::new(0));
        let policy = LegacyPolicy(backoff_hint_calls.clone());
        let failing_service = tower::service_fn(|_| -> TransportFut<'static> {
            Box::pin(async { Err(TransportErrorKind::custom_str("test error")) })
        });
        let mut service =
            RetryBackoffLayer::new_with_policy(3, 0, u64::MAX, policy).layer(failing_service);
        let request = RequestPacket::Single(
            alloy_json_rpc::Request::new("test", alloy_json_rpc::Id::Number(1), ())
                .serialize()
                .unwrap(),
        );

        assert!(service.call(request).await.is_err());
        assert_eq!(backoff_hint_calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn request_queue_count_decrements_when_future_is_dropped() {
        let pending_service =
            tower::service_fn(|_| -> TransportFut<'static> { Box::pin(std::future::pending()) });
        let mut service = RetryBackoffLayer::new(1, 1, 1).layer(pending_service);
        let requests_enqueued = service.requests_enqueued.clone();
        let request = RequestPacket::Single(
            alloy_json_rpc::Request::new("test", alloy_json_rpc::Id::Number(1), ())
                .serialize()
                .unwrap(),
        );

        let mut future = service.call(request);
        assert!(futures::poll!(&mut future).is_pending());
        assert_eq!(requests_enqueued.load(Ordering::SeqCst), 1);

        drop(future);
        assert_eq!(requests_enqueued.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn test_compute_units_per_second() {
        let offset = compute_unit_offset_in_secs(17, 10, 0, 0);
        assert_eq!(offset, 0);
        let offset = compute_unit_offset_in_secs(17, 10, 2, 2);
        assert_eq!(offset, 2);
    }

    #[test]
    fn test_compute_unit_offset_with_zero_avg_cost() {
        // A zero `avg_cost` is clamped to `1` and must not panic.
        let offset = compute_unit_offset_in_secs(0, 10, 0, 0);
        assert_eq!(offset, 0);
        let offset = compute_unit_offset_in_secs(0, 10, 20, 20);
        assert_eq!(offset, 2);
    }

    #[tokio::test]
    async fn retry_with_zero_avg_cost_does_not_panic() {
        // Regression test: a retryable error used to divide by zero and panic when the
        // average unit cost was configured as `0`.
        let inner = tower::service_fn(|_| -> TransportFut<'static> {
            Box::pin(async { Err(TransportErrorKind::custom_str("429 Too Many Requests")) })
        });
        let mut service = RetryBackoffLayer::new(1, 0, 10).with_avg_unit_cost(0).layer(inner);
        let request = RequestPacket::Single(
            alloy_json_rpc::Request::new("test", alloy_json_rpc::Id::Number(1), ())
                .serialize()
                .unwrap(),
        );

        let err = service.call(request).await.unwrap_err();
        assert!(err.to_string().contains("Max retries exceeded"));
    }

    #[tokio::test]
    async fn retry_exhaustion_preserves_http_error() {
        for max_retries in [0, 1] {
            let inner = tower::service_fn(|_| -> TransportFut<'static> {
                Box::pin(async {
                    Err(TransportErrorKind::http_error_with_retry_after(
                        429,
                        "rate limited".to_owned(),
                        Some(Duration::ZERO),
                    ))
                })
            });
            let mut service = RetryBackoffLayer::new(max_retries, 0, 10).layer(inner);
            let request = RequestPacket::Single(
                alloy_json_rpc::Request::new("test", alloy_json_rpc::Id::Number(1), ())
                    .serialize()
                    .unwrap(),
            );

            let err = service.call(request).await.unwrap_err();
            assert_eq!(
                err.to_string(),
                "Max retries exceeded HTTP error 429 with body: rate limited"
            );
            let TransportError::Transport(kind) = err else { panic!("expected transport error") };
            let source = kind.as_custom().unwrap().source().unwrap();
            let source = source.downcast_ref::<TransportError>().unwrap();
            let TransportError::Transport(source) = source else { panic!("expected HTTP error") };
            assert_eq!(source.as_http_error().unwrap().status, 429);
            assert_eq!(source.as_http_error().unwrap().body, "rate limited");
            assert_eq!(source.retry_after(), Some(Duration::ZERO));
        }
    }

    #[tokio::test]
    async fn retry_exhaustion_preserves_rpc_error() {
        let inner = tower::service_fn(|_| -> TransportFut<'static> {
            Box::pin(async {
                Err(TransportError::ErrorResp(
                    serde_json::from_str(
                        r#"{"code":-32005,"message":"rate limited","data":{"limit":10}}"#,
                    )
                    .unwrap(),
                ))
            })
        });
        let mut service = RetryBackoffLayer::new(0, 0, 10).layer(inner);
        let request = RequestPacket::Single(
            alloy_json_rpc::Request::new("test", alloy_json_rpc::Id::Number(1), ())
                .serialize()
                .unwrap(),
        );

        let err = service.call(request).await.unwrap_err();
        let TransportError::Transport(kind) = err else { panic!("expected transport error") };
        let source = kind.as_custom().unwrap().source().unwrap();
        let source = source.downcast_ref::<TransportError>().unwrap();
        let TransportError::ErrorResp(source) = source else { panic!("expected RPC error") };
        assert_eq!(source.code, -32005);
        assert_eq!(source.message, "rate limited");
        assert_eq!(source.data.as_ref().unwrap().get(), r#"{"limit":10}"#);
    }

    #[tokio::test]
    async fn request_retains_only_one_inner_service_clone() {
        let state = Arc::new(AtomicU32::new(0));
        let inner_state = state.clone();
        let inner = tower::service_fn(move |_| -> TransportFut<'static> {
            inner_state.fetch_add(1, Ordering::Relaxed);
            Box::pin(std::future::pending())
        });
        let mut service = RetryBackoffLayer::new(1, 0, 10).layer(inner);
        let request = RequestPacket::Single(
            alloy_json_rpc::Request::new("test", alloy_json_rpc::Id::Number(1), ())
                .serialize()
                .unwrap(),
        );

        let mut future = service.call(request);
        // The observer, replacement service, and in-flight service each own one reference.
        assert_eq!(Arc::strong_count(&state), 3);
        assert!(futures::poll!(&mut future).is_pending());
        assert_eq!(state.load(Ordering::Relaxed), 1);
        assert_eq!(Arc::strong_count(&state), 3);

        drop(future);
        assert_eq!(Arc::strong_count(&state), 2);
    }

    #[tokio::test]
    async fn retries_wait_for_inner_readiness() {
        let calls = Arc::new(AtomicU32::new(0));
        let inner_calls = calls.clone();
        let inner = tower::service_fn(move |_| -> TransportFut<'static> {
            inner_calls.fetch_add(1, Ordering::Relaxed);
            Box::pin(async {
                // Holds the permit while the other request asks for it.
                tokio::task::yield_now().await;
                Err(TransportErrorKind::http_error(429, "rate limited".to_owned()))
            })
        });
        // Panics when it is called without the permit that `poll_ready` acquires.
        let inner = ConcurrencyLimit::new(inner, 1)
            .map_future(|future| -> TransportFut<'static> { Box::pin(future) });
        let service = RetryBackoffLayer::new(2, 0, u64::MAX).layer(inner);
        let request = RequestPacket::Single(
            alloy_json_rpc::Request::new("test", alloy_json_rpc::Id::Number(1), ())
                .serialize()
                .unwrap(),
        );

        // Both requests compete for the only permit, so retries have to wait for it.
        let (first, second) =
            tokio::join!(service.clone().oneshot(request.clone()), service.oneshot(request));
        for result in [first, second] {
            assert_eq!(
                result.unwrap_err().to_string(),
                "Max retries exceeded HTTP error 429 with body: rate limited"
            );
        }
        assert_eq!(calls.load(Ordering::Relaxed), 6);
    }

    #[tokio::test]
    async fn readiness_error_ends_retries() {
        /// Fails every call, and is no longer ready after the first one.
        #[derive(Clone, Default)]
        struct ClosesAfterCall {
            calls: Arc<AtomicU32>,
        }

        impl Service<RequestPacket> for ClosesAfterCall {
            type Response = ResponsePacket;
            type Error = TransportError;
            type Future = TransportFut<'static>;

            fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
                Poll::Ready(if self.calls.load(Ordering::Relaxed) == 0 {
                    Ok(())
                } else {
                    Err(TransportErrorKind::http_error(503, "closed".to_owned()))
                })
            }

            fn call(&mut self, _request: RequestPacket) -> Self::Future {
                self.calls.fetch_add(1, Ordering::Relaxed);
                Box::pin(async {
                    Err(TransportErrorKind::http_error(429, "rate limited".to_owned()))
                })
            }
        }

        let inner = ClosesAfterCall::default();
        let calls = inner.calls.clone();
        let service = RetryBackoffLayer::new(3, 0, 10).layer(inner);
        let request = RequestPacket::Single(
            alloy_json_rpc::Request::new("test", alloy_json_rpc::Id::Number(1), ())
                .serialize()
                .unwrap(),
        );

        // The policy would retry a 503 returned by `call`.
        let err = service.oneshot(request).await.unwrap_err();
        assert_eq!(err.to_string(), "HTTP error 503 with body: closed");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }
}

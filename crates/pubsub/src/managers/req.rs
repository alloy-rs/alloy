use crate::managers::InFlight;
use alloy_json_rpc::{ErrorPayload, Id, Response, SubId};
use alloy_primitives::{map::HashMap, B256};
use alloy_transport::{TransportErrorKind, TransportResult};
use serde_json::value::RawValue;

/// Maximum number of times a single in-flight request may be re-issued across
/// reconnects before being dropped with a `backend_gone` error.
const MAX_REQUEST_REISSUES: u32 = 3;

/// The first ID of requests that the service issues itself, the largest integer that every JSON
/// parser represents exactly. These IDs count down, as callers allocate theirs from zero up.
const FIRST_SERVICE_ID: u64 = (1 << 53) - 1;

/// Request count below which [`RequestManager::insert`] never prunes.
const MIN_PRUNE_AT: usize = 64;

/// Manages in-flight requests.
#[derive(Debug, Default)]
pub(crate) struct RequestManager {
    /// In-flight requests, with the number of times each was re-issued across reconnects.
    reqs: HashMap<Id, (InFlight, u32)>,
    /// Number of IDs allocated for requests that the service issues itself.
    service_ids: u64,
    /// Request count at which [`Self::insert`] next prunes requests whose caller stopped waiting.
    prune_at: usize,
    /// Whether the current backend answered any request.
    answered: bool,
    /// Consecutive backends that died with requests pending and none answered.
    unhealthy_backends: u32,
}

impl RequestManager {
    /// Get the number of in-flight requests.
    pub(crate) fn len(&self) -> usize {
        self.reqs.len()
    }

    /// Allocate an ID for a request that the service issues itself.
    pub(crate) const fn next_service_id(&mut self) -> Id {
        let id = FIRST_SERVICE_ID - self.service_ids;
        self.service_ids += 1;
        Id::Number(id)
    }

    /// Discard requests whose callers are no longer waiting, except for subscribe requests that
    /// `is_active` does not know by their local ID.
    pub(crate) fn remove_cancelled(&mut self, is_active: impl Fn(&B256) -> bool) {
        // Active subscriptions are sent again after a reconnect, so re-issuing a resubscription
        // that the previous backend did not acknowledge would subscribe twice.
        self.reqs.retain(|_, (req, _)| {
            !req.tx.is_closed() || (req.is_subscription() && !is_active(&req.request.params_hash()))
        });
    }

    /// Account for the death of the current backend, and return the number of consecutive backends
    /// that died with requests pending and none answered, including this one.
    ///
    /// Returns 0 for a backend that died idle, which leaves the count unchanged.
    pub(crate) fn count_backend_death(&mut self) -> u32 {
        if std::mem::take(&mut self.answered) {
            self.unhealthy_backends = 0;
        } else if self.reqs.is_empty() {
            return 0;
        } else {
            self.unhealthy_backends = self.unhealthy_backends.saturating_add(1);
        }
        self.unhealthy_backends
    }

    /// Insert a new in-flight request.
    ///
    /// Requests whose caller stopped waiting are removed once the requests double from what the
    /// last removal left, or reach [`MIN_PRUNE_AT`]. Subscribe requests are kept, so that a late
    /// response can still be unsubscribed.
    pub(crate) fn insert(&mut self, in_flight: InFlight) {
        if self.reqs.len() >= self.prune_at {
            self.reqs.retain(|_, (req, _)| !req.tx.is_closed() || req.is_subscription());
            self.prune_at = (2 * self.reqs.len()).max(MIN_PRUNE_AT);
            self.reqs.shrink_to(self.prune_at);
        }
        self.reqs.insert(in_flight.request.id().clone(), (in_flight, 0));
    }

    /// Drain all pending requests when the service terminates.
    pub(crate) fn drain(&mut self) -> impl Iterator<Item = InFlight> + '_ {
        self.reqs.drain().map(|(_, (request, _))| request)
    }

    /// Handle a response by sending the payload to the waiter.
    ///
    /// If the request created a new subscription, this function returns the
    /// subscription ID and the in-flight request for conversion to an
    /// `ActiveSubscription`. If a subscribe request that nobody waits for
    /// failed, this function returns its request ID and local ID.
    pub(crate) fn handle_response(&mut self, resp: Response) -> Option<SubResponse> {
        let (in_flight, _) = self.reqs.remove(&resp.id)?;
        self.answered = true;

        // The error is lost in `fulfill` when there is no waiter. Its data is peer-controlled and
        // may be large, so only its code and message are kept.
        let failed = (in_flight.is_subscription() && in_flight.tx.is_closed()).then(|| {
            SubResponse::Failed {
                id: in_flight.request.id().clone(),
                local_id: in_flight.request.params_hash(),
                error: resp.payload.as_error().map(|error| ErrorPayload {
                    code: error.code,
                    message: error.message.clone(),
                    data: None,
                }),
            }
        });

        match in_flight.fulfill(resp) {
            Some((server_id, in_flight)) => Some(SubResponse::Created(server_id, in_flight)),
            None => failed,
        }
    }

    /// Re-issue each in-flight request through `dispatch`, bumping its reconnect
    /// count only once the dispatch succeeds. Requests that have already been
    /// re-issued [`MAX_REQUEST_REISSUES`] times are drained with a `backend_gone`
    /// error instead.
    ///
    /// Stops dispatching at the first error and returns it. Requests that were not
    /// dispatched stay in flight with their count unchanged.
    pub(crate) fn reissue_or_drain(
        &mut self,
        mut dispatch: impl FnMut(Box<RawValue>) -> TransportResult<()>,
    ) -> TransportResult<()> {
        let reqs = std::mem::take(&mut self.reqs);
        let mut result = Ok(());

        for (id, (in_flight, mut reconnect_count)) in reqs {
            if reconnect_count >= MAX_REQUEST_REISSUES {
                warn!(
                    id = %id,
                    reconnect_count,
                    "Dropping in-flight request after too many reconnects"
                );
                let _ = in_flight.tx.send(Err(TransportErrorKind::backend_gone()));
                continue;
            }

            if result.is_ok() {
                result = dispatch(in_flight.request.serialized().to_owned());
                if result.is_ok() {
                    reconnect_count += 1;
                }
            }
            self.reqs.insert(id, (in_flight, reconnect_count));
        }

        result
    }
}

/// The outcome of a response that concerns a subscription.
#[derive(Debug)]
pub(crate) enum SubResponse {
    /// The request created a subscription with this server ID.
    Created(SubId, InFlight),
    /// A subscribe request that nobody waits for failed.
    Failed {
        /// The ID of the request that failed.
        id: Id,
        /// The local ID of the subscription that the request belongs to.
        local_id: B256,
        /// The code and message of the error that the server responded with, if any, without its
        /// data.
        error: Option<ErrorPayload>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_json_rpc::Request;

    #[test]
    fn backend_death_count_skips_idle_and_answered_backends() {
        let request = || {
            let req = Request::new("eth_getLogs", Id::Number(1), ()).serialize().unwrap();
            InFlight::new(req, 16).0
        };
        let mut reqs = RequestManager::default();
        reqs.insert(request());
        assert_eq!(reqs.count_backend_death(), 1);
        assert_eq!(reqs.count_backend_death(), 2);

        let _ = reqs.drain().count();
        assert_eq!(reqs.count_backend_death(), 0);

        reqs.insert(request());
        assert_eq!(reqs.count_backend_death(), 3);

        reqs.handle_response(
            serde_json::from_str(r#"{"jsonrpc":"2.0","id":1,"result":"0x1"}"#).unwrap(),
        );
        reqs.insert(request());
        assert_eq!(reqs.count_backend_death(), 0);
        assert_eq!(reqs.count_backend_death(), 1);
    }

    #[test]
    fn failed_dispatch_does_not_use_reissue_budget() {
        let req = Request::new("eth_getLogs", Id::Number(1), ()).serialize().unwrap();
        let (in_flight, mut rx) = InFlight::new(req, 16);
        let mut reqs = RequestManager::default();
        reqs.insert(in_flight);

        // Failed dispatches never reached a backend, so the request stays in flight.
        for _ in 0..=MAX_REQUEST_REISSUES {
            reqs.reissue_or_drain(|_| Err(TransportErrorKind::backend_gone())).unwrap_err();
        }
        for _ in 0..MAX_REQUEST_REISSUES {
            reqs.reissue_or_drain(|_| Ok(())).unwrap();
        }
        assert!(rx.try_recv().is_err(), "request should still be in flight");

        // The budget is now used up by successful dispatches.
        reqs.reissue_or_drain(|_| panic!("drained request should not be dispatched")).unwrap();
        assert!(rx.try_recv().unwrap().is_err(), "request should be drained with an error");
    }

    #[test]
    fn insert_prunes_abandoned_requests() {
        let insert = |reqs: &mut RequestManager, method, id| {
            let req = Request::new(method, Id::Number(id), ()).serialize().unwrap();
            let (in_flight, rx) = InFlight::new(req, 16);
            reqs.insert(in_flight);
            rx
        };
        let mut reqs = RequestManager::default();

        drop(insert(&mut reqs, "eth_subscribe", 0));
        let mut live: Vec<_> = (1..10).map(|id| insert(&mut reqs, "eth_call", id)).collect();
        for id in 10..100 {
            drop(insert(&mut reqs, "eth_call", id));
        }
        assert!(reqs.len() <= MIN_PRUNE_AT, "{}", reqs.len());
        assert!((0..10).all(|id| reqs.reqs.contains_key(&Id::Number(id))));

        live.extend((100..10_100).map(|id| insert(&mut reqs, "eth_call", id)));
        drop(live);
        for id in 10_100..30_000 {
            drop(insert(&mut reqs, "eth_call", id));
        }
        assert!(reqs.reqs.capacity() <= 2 * MIN_PRUNE_AT, "{}", reqs.reqs.capacity());
        assert!(reqs.reqs.contains_key(&Id::Number(0)));
    }
}

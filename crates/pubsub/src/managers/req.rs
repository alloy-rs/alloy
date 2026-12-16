use crate::managers::InFlight;
use alloy_json_rpc::{Id, Response, SubId};
use alloy_primitives::map::HashMap;
use alloy_transport::{TransportErrorKind, TransportResult};
use serde_json::value::RawValue;

/// Maximum number of times a single in-flight request may be re-issued across
/// reconnects before being dropped with a `backend_gone` error.
const MAX_REQUEST_REISSUES: u32 = 3;

/// Manages in-flight requests.
#[derive(Debug, Default)]
pub(crate) struct RequestManager {
    /// In-flight requests, with the number of times each was re-issued across reconnects.
    reqs: HashMap<Id, (InFlight, u32)>,
}

impl RequestManager {
    /// Get the number of in-flight requests.
    pub(crate) fn len(&self) -> usize {
        self.reqs.len()
    }

    /// Retain the requests selected for replay on a new connection.
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&Id, &mut InFlight) -> bool) {
        self.reqs.retain(|id, (in_flight, _)| keep(id, in_flight));
    }

    /// Returns `true` if a request with this ID is in flight.
    pub(crate) fn contains(&self, id: &Id) -> bool {
        self.reqs.contains_key(id)
    }

    /// Insert a new in-flight request.
    pub(crate) fn insert(&mut self, in_flight: InFlight) {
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
    /// `ActiveSubscription`.
    pub(crate) fn handle_response(&mut self, resp: Response) -> Option<(SubId, InFlight)> {
        if let Some((in_flight, _)) = self.reqs.remove(&resp.id) {
            return in_flight.fulfill(resp);
        }
        None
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

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_json_rpc::Request;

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
}

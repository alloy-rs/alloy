use crate::{managers::ActiveSubscription, RawSubscription};
use alloy_json_rpc::{EthNotification, Id, SerializedRequest, SubId};
use alloy_primitives::B256;
use bimap::BiBTreeMap;
use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub(crate) struct SubscriptionManager {
    /// The subscriptions.
    local_to_sub: BiBTreeMap<B256, ActiveSubscription>,
    /// Tracks the CURRENT server id for a subscription.
    local_to_server: BiBTreeMap<B256, SubId>,
    /// Number of subscribe responses delivered per local id. Identical
    /// requests share one subscription, so it stays open until each of them
    /// has been released.
    holders: BTreeMap<B256, usize>,
}

impl SubscriptionManager {
    /// Get an iterator over the subscriptions.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&B256, &ActiveSubscription)> {
        self.local_to_sub.iter()
    }

    /// Get the number of subscriptions.
    pub(crate) fn len(&self) -> usize {
        self.local_to_sub.len()
    }

    /// Returns true if a subscription with this local_id exists.
    pub(crate) fn contains(&self, local_id: &B256) -> bool {
        self.local_to_sub.contains_left(local_id)
    }

    /// Insert or update the server_id for a subscription, reusing the precomputed local alias.
    pub(crate) fn upsert(
        &mut self,
        local_id: B256,
        request: SerializedRequest,
        server_id: SubId,
        channel_size: usize,
    ) {
        self.local_to_server.insert(local_id, server_id);
        if let Some(sub) = self.local_to_sub.get_by_left(&local_id) {
            sub.drop_pending_initial_rx();
        } else {
            self.local_to_sub
                .insert(local_id, ActiveSubscription::new(local_id, request, channel_size));
        }
    }

    /// De-alias an alias, getting the original ID.
    pub(crate) fn local_id_for(&self, server_id: &SubId) -> Option<B256> {
        self.local_to_server.get_by_right(server_id).copied()
    }

    /// De-alias an alias, getting the original ID.
    pub(crate) fn server_id_for(&self, local_id: &B256) -> Option<&SubId> {
        self.local_to_server.get_by_left(local_id)
    }

    /// Get the ID of the request that the subscription was created with, which is also the ID of
    /// the request that re-subscribes it after a reconnect.
    pub(crate) fn request_id_for(&self, local_id: &B256) -> Option<&Id> {
        self.local_to_sub.get_by_left(local_id).map(|sub| sub.request().id())
    }

    /// Drop all server_ids.
    pub(crate) fn drop_server_ids(&mut self) {
        self.local_to_server.clear();
    }

    /// Record that a subscribe response for this local_id was delivered.
    pub(crate) fn acquire(&mut self, local_id: B256) {
        *self.holders.entry(local_id).or_default() += 1;
    }

    /// Release one holder of a subscription. Returns `true` if it was the last
    /// one, in which case the caller should remove the subscription.
    pub(crate) fn release(&mut self, local_id: B256) -> bool {
        match self.holders.get_mut(&local_id) {
            Some(count) if *count > 1 => {
                *count -= 1;
                false
            }
            _ => true,
        }
    }

    /// Remove a subscription by its local_id.
    pub(crate) fn remove_sub(&mut self, local_id: B256) {
        self.close_sub(local_id);
        let _ = self.holders.remove(&local_id);
    }

    /// Close a subscription, so that its receivers see the channel close, but keep its holders.
    ///
    /// The holders have not released the subscription yet, and a new subscription with the same
    /// params shares the local ID. Resetting the holders would let a holder of the closed
    /// subscription release the new one.
    ///
    /// Holders are counted, not identified. A holder that resubscribes without releasing the
    /// closed subscription is counted twice, so a single unsubscribe no longer cancels the new
    /// subscription on the server, which keeps it until the connection closes.
    pub(crate) fn close_sub(&mut self, local_id: B256) {
        let _ = self.local_to_sub.remove_by_left(&local_id);
        let _ = self.local_to_server.remove_by_left(&local_id);
    }

    /// Notify the subscription channel of a new value, if the sub is known,
    /// and if any receiver exists. If the sub id is unknown, or no receiver
    /// exists, the notification is dropped.
    pub(crate) fn notify(&mut self, notification: EthNotification) {
        if let Some(local_id) = self.local_id_for(&notification.subscription) {
            if let Some(sub) = self.local_to_sub.get_by_left(&local_id) {
                sub.notify(notification.result);
            }
        }
    }

    /// Get a receiver for a subscription.
    pub(crate) fn get_subscription(&self, local_id: B256) -> Option<RawSubscription> {
        self.local_to_sub.get_by_left(&local_id).map(ActiveSubscription::subscribe)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_json_rpc::Request;
    use alloy_primitives::U256;
    use serde_json::value::RawValue;

    fn make_sub_request(id: u64, topic: &str) -> SerializedRequest {
        Request::new("eth_subscribe", id.into(), [topic]).serialize().unwrap()
    }

    fn make_notification(server_id: SubId, payload: &str) -> EthNotification {
        EthNotification {
            subscription: server_id,
            result: RawValue::from_string(payload.to_owned()).unwrap(),
        }
    }

    #[test]
    fn upsert_preserves_initial_receiver_and_pending_drop_semantics() {
        // Case 1: duplicate upsert on an empty channel keeps the initial receiver parked so
        // notifications arriving afterwards are delivered to the first subscriber.
        let mut mgr = SubscriptionManager::default();
        let req = make_sub_request(1, "newHeads");
        let local_id = req.params_hash();
        let s1 = SubId::from(U256::from(1u64));
        let s2 = SubId::from(U256::from(2u64));
        mgr.upsert(local_id, req.clone(), s1, 4);
        mgr.upsert(local_id, req.clone(), s2.clone(), 4);
        mgr.notify(make_notification(s2, r#""block1""#));
        let mut rx = mgr.get_subscription(local_id).unwrap();
        assert_eq!(rx.rx.try_recv().unwrap().get(), r#""block1""#);

        // Case 2: duplicate upsert while pending notifications are queued drops the parked initial
        // receiver (matching prior dropped `get_subscription` side effect).
        let mut mgr = SubscriptionManager::default();
        let s1 = SubId::from(U256::from(10u64));
        let s2 = SubId::from(U256::from(11u64));
        mgr.upsert(local_id, req.clone(), s1.clone(), 4);
        mgr.notify(make_notification(s1, r#""queued""#));
        mgr.upsert(local_id, req.clone(), s2.clone(), 4);
        let mut rx = mgr.get_subscription(local_id).unwrap();
        assert!(rx.rx.try_recv().is_err());
        mgr.notify(make_notification(s2, r#""after""#));
        assert_eq!(rx.rx.try_recv().unwrap().get(), r#""after""#);

        // Case 3: duplicate upsert after initial receiver handoff leaves existing subscriber live.
        let mut mgr = SubscriptionManager::default();
        let s1 = SubId::from(U256::from(20u64));
        let s2 = SubId::from(U256::from(21u64));
        mgr.upsert(local_id, req.clone(), s1.clone(), 4);
        mgr.notify(make_notification(s1, r#""first""#));
        let mut handed_out = mgr.get_subscription(local_id).unwrap();
        mgr.upsert(local_id, req, s2.clone(), 4);
        mgr.notify(make_notification(s2, r#""second""#));
        assert_eq!(handed_out.rx.try_recv().unwrap().get(), r#""first""#);
        assert_eq!(handed_out.rx.try_recv().unwrap().get(), r#""second""#);
    }
}

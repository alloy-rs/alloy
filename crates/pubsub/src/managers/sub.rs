use crate::{managers::ActiveSubscription, RawSubscription};
use alloy_json_rpc::{EthNotification, SerializedRequest, SubId};
use alloy_primitives::B256;
use bimap::BiBTreeMap;
use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub(crate) struct SubscriptionManager {
    /// The subscriptions.
    local_to_sub: BiBTreeMap<B256, ActiveSubscription>,
    /// Tracks the CURRENT server id for a subscription.
    local_to_server: BiBTreeMap<B256, SubId>,
    /// Server ids of subscribe responses that were unclaimed, or that a later response replaced.
    /// They are kept, even without a subscription, while a subscribe is in flight: a server
    /// that merges subscriptions can repeat one of them in its response.
    kept_server_ids: BTreeMap<B256, Vec<SubId>>,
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

    /// Insert a subscription.
    fn insert(
        &mut self,
        request: SerializedRequest,
        server_id: SubId,
        channel_size: usize,
    ) -> RawSubscription {
        let active = ActiveSubscription::new(request, channel_size);
        let sub = active.subscribe();

        let local_id = active.local_id;
        self.local_to_server.insert(local_id, server_id);
        self.local_to_sub.insert(local_id, active);

        sub
    }

    /// Insert or update the server_id for a subscription.
    pub(crate) fn upsert(
        &mut self,
        request: SerializedRequest,
        server_id: SubId,
        channel_size: usize,
    ) -> RawSubscription {
        let local_id = request.params_hash();

        // If we already know a subscription with the exact params,
        // we can just update the server_id and get a new listener.
        if self.local_to_sub.contains_left(&local_id) {
            self.change_server_id(local_id, server_id);
            self.get_subscription(local_id).expect("checked existence")
        } else {
            self.insert(request, server_id, channel_size)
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

    /// Drop all server_ids.
    pub(crate) fn drop_server_ids(&mut self) {
        self.local_to_server.clear();
        self.kept_server_ids.clear();
    }

    /// Change the server_id of a subscription. The server_id that it replaces is kept.
    fn change_server_id(&mut self, local_id: B256, server_id: SubId) {
        if let Some((_, replaced)) = self.local_to_server.remove_by_left(&local_id) {
            self.keep_server_id(local_id, replaced);
        }
        self.local_to_server.insert(local_id, server_id);
    }

    /// Keep a server_id that a subscribe response for this local_id carried.
    pub(crate) fn keep_server_id(&mut self, local_id: B256, server_id: SubId) {
        let kept = self.kept_server_ids.entry(local_id).or_default();
        if !kept.contains(&server_id) {
            kept.push(server_id);
        }
    }

    /// Whether a server_id is kept.
    pub(crate) fn has_kept_server_ids(&self) -> bool {
        !self.kept_server_ids.is_empty()
    }

    /// Take the kept server_ids that no subscription routes, each with its local_id. A server
    /// that merges subscriptions can repeat a server_id, so any local_id can route a kept one.
    pub(crate) fn take_unrouted(&mut self) -> Vec<(B256, SubId)> {
        let kept = std::mem::take(&mut self.kept_server_ids);
        kept.into_iter()
            .flat_map(|(local_id, server_ids)| server_ids.into_iter().map(move |id| (local_id, id)))
            .filter(|(_, server_id)| !self.local_to_server.contains_right(server_id))
            .collect()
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
        let _ = self.local_to_sub.remove_by_left(&local_id);
        let _ = self.local_to_server.remove_by_left(&local_id);
        let _ = self.holders.remove(&local_id);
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

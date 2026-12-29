use alloy_json_rpc::{Id, Request, RequestPacket, ResponsePacket, SerializedRequest};
use alloy_primitives::B256;
use alloy_pubsub::{ConnectionHandle, ConnectionInterface, PubSubConnect, PubSubFrontend};
use alloy_transport::{TransportErrorKind, TransportResult};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    future::Future,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{sync::broadcast::error::RecvError, time::Instant};

const MAX_RETRIES: u32 = 3;

#[derive(Clone, Debug, Default)]
struct MockConnect {
    backends: Arc<Mutex<VecDeque<ConnectionHandle>>>,
    reconnects: Arc<AtomicUsize>,
}

impl PubSubConnect for MockConnect {
    fn is_local(&self) -> bool {
        true
    }

    async fn connect(&self) -> TransportResult<ConnectionHandle> {
        self.backends
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| TransportErrorKind::custom_str("no backend left"))
    }

    async fn try_reconnect(&self) -> TransportResult<ConnectionHandle> {
        self.reconnects.fetch_add(1, Ordering::SeqCst);
        self.connect().await
    }
}

#[derive(Debug)]
struct Backend(ConnectionInterface);

impl Backend {
    async fn recv(&mut self) -> Value {
        let req = within(self.0.recv_from_frontend()).await.expect("service dropped the backend");
        serde_json::from_str(req.get()).unwrap()
    }

    fn send(&self, item: Value) {
        self.0.send_to_frontend(serde_json::from_str(&item.to_string()).unwrap()).unwrap();
    }

    fn respond(&self, id: u64, result: Value) {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn respond_err(&self, id: u64, code: i64, message: &str) {
        self.send(
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
        );
    }

    fn notify(&self, server_id: &str, result: Value) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "eth_subscription",
            "params": { "subscription": server_id, "result": result },
        }));
    }

    fn close(self) {
        self.0.close_with_error();
    }
}

async fn spawn_service<const N: usize>() -> (PubSubFrontend, MockConnect, [Backend; N]) {
    spawn_service_with(MAX_RETRIES).await
}

async fn spawn_service_with<const N: usize>(
    max_retries: u32,
) -> (PubSubFrontend, MockConnect, [Backend; N]) {
    let connector = MockConnect::default();
    let backends = std::array::from_fn(|_| {
        let (handle, interface) = ConnectionHandle::new();
        connector.backends.lock().unwrap().push_back(handle.with_max_retries(max_retries));
        Backend(interface)
    });
    let frontend = connector.clone().into_service().await.unwrap();
    (frontend, connector, backends)
}

async fn within<F: Future>(fut: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(60), fut).await.expect("pubsub service stalled")
}

fn request(method: &'static str, id: u64, params: Value) -> SerializedRequest {
    Request::new(method, Id::Number(id), params).serialize().unwrap()
}

fn to_json(req: &SerializedRequest) -> Value {
    serde_json::from_str(req.serialized().get()).unwrap()
}

async fn subscribe(
    frontend: &PubSubFrontend,
    backend: &mut Backend,
    id: u64,
    params: Value,
    server_id: &str,
) -> B256 {
    let resp = tokio::spawn(frontend.send(request("eth_subscribe", id, params)));
    assert_eq!(backend.recv().await["method"], "eth_subscribe");
    backend.respond(id, json!(server_id));
    let resp = within(resp).await.unwrap().unwrap();
    serde_json::from_str(resp.payload.as_success().unwrap().get()).unwrap()
}

/// Asserts that a request sent now is the next one on the wire, i.e. that the service dispatched
/// nothing else for the instructions queued before it.
async fn probe(frontend: &PubSubFrontend, backend: &mut Backend, id: u64) {
    let resp = tokio::spawn(frontend.send(request("eth_blockNumber", id, json!([]))));
    let req = backend.recv().await;
    assert_eq!((&req["method"], &req["id"]), (&json!("eth_blockNumber"), &json!(id)), "{req}");
    backend.respond(id, json!("0x1"));
    within(resp).await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn reconnect_reissues_pending_request() {
    let (frontend, _, [mut first, mut second]) = spawn_service().await;
    let req = request("eth_blockNumber", 7, json!([]));
    let expected = to_json(&req);

    let resp = tokio::spawn(frontend.send(req));
    assert_eq!(first.recv().await, expected);
    first.close();

    assert_eq!(second.recv().await, expected);
    second.respond(7, json!("0x10"));

    let resp = within(resp).await.unwrap().unwrap();
    assert_eq!(resp.id, Id::Number(7));
    assert_eq!(resp.payload.as_success().unwrap().get(), r#""0x10""#);
}

#[tokio::test(start_paused = true)]
async fn reconnect_resubscribes_under_new_server_id() {
    let (frontend, _, [mut first, mut second]) = spawn_service().await;
    let expected = to_json(&request("eth_subscribe", 1, json!(["newHeads"])));
    let local_id = subscribe(&frontend, &mut first, 1, json!(["newHeads"]), "0xaaa").await;
    let mut sub = frontend.get_subscription(local_id).await.unwrap();
    first.notify("0xaaa", json!(1));
    assert_eq!(within(sub.recv()).await.unwrap().get(), "1");

    first.close();
    assert_eq!(second.recv().await, expected);
    second.notify("0xaaa", json!(2));
    second.respond(1, json!("0xbbb"));
    second.notify("0xaaa", json!(3));
    second.notify("0xbbb", json!(4));

    assert_eq!(within(sub.recv()).await.unwrap().get(), "4");
    assert!(sub.is_empty());
    assert!(frontend.get_subscription(local_id).await.unwrap().same_channel(&sub));
}

#[tokio::test(start_paused = true)]
async fn unacknowledged_resubscription_is_sent_once_per_backend() {
    let (frontend, _, [mut first, mut second, mut third]) = spawn_service().await;
    let local_id = subscribe(&frontend, &mut first, 1, json!(["newHeads"]), "0xaaa").await;
    let mut sub = frontend.get_subscription(local_id).await.unwrap();

    first.close();
    let resub = second.recv().await;
    second.close();
    assert_eq!(third.recv().await, resub);

    // The next request that the backend receives is this one.
    let resp = tokio::spawn(frontend.send(request("eth_blockNumber", 2, json!([]))));
    assert_eq!(third.recv().await["method"], "eth_blockNumber");
    third.respond(2, json!("0x10"));
    within(resp).await.unwrap().unwrap();

    third.respond(1, json!("0xbbb"));
    third.notify("0xbbb", json!(1));
    assert_eq!(within(sub.recv()).await.unwrap().get(), "1");
}

#[tokio::test(start_paused = true)]
async fn rejected_resubscription_closes_subscription() {
    let (frontend, _, [mut first, mut second]) = spawn_service().await;
    let local_id = subscribe(&frontend, &mut first, 1, json!(["newHeads"]), "0xaaa").await;
    let mut sub = frontend.get_subscription(local_id).await.unwrap();

    first.close();
    assert_eq!(second.recv().await["method"], "eth_subscribe");
    second.respond_err(1, -32600, "rejected");

    assert_eq!(within(sub.recv()).await.unwrap_err(), RecvError::Closed);
    assert!(frontend.get_subscription(local_id).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn closed_subscription_does_not_reset_holders() {
    let (frontend, _, [mut first, mut second]) = spawn_service().await;
    let local_id = subscribe(&frontend, &mut first, 1, json!(["newHeads"]), "0xaaa").await;
    let mut old = frontend.get_subscription(local_id).await.unwrap();

    first.close();
    assert_eq!(second.recv().await["id"], 1);
    second.respond_err(1, -32600, "rejected");
    assert_eq!(within(old.recv()).await.unwrap_err(), RecvError::Closed);

    // A new subscription with the same params shares the local ID.
    assert_eq!(subscribe(&frontend, &mut second, 2, json!(["newHeads"]), "0xbbb").await, local_id);
    let mut new = frontend.get_subscription(local_id).await.unwrap();

    // The holder of the closed subscription releases it, which does not cancel the new one: the
    // next request that the backend receives is this one.
    frontend.unsubscribe(local_id).unwrap();
    let resp = tokio::spawn(frontend.send(request("eth_blockNumber", 3, json!([]))));
    assert_eq!(second.recv().await["method"], "eth_blockNumber");
    second.respond(3, json!("0x10"));
    within(resp).await.unwrap().unwrap();
    second.notify("0xbbb", json!(1));
    assert_eq!(within(new.recv()).await.unwrap().get(), "1");

    // The holder of the new subscription does.
    frontend.unsubscribe(local_id).unwrap();
    let unsubscribe = second.recv().await;
    assert_eq!(unsubscribe["method"], "eth_unsubscribe");
    assert_eq!(unsubscribe["params"], json!(["0xbbb"]));
}

#[tokio::test(start_paused = true)]
async fn failed_duplicate_subscribe_does_not_close_pending_resubscription() {
    let (frontend, _, [mut first, mut second]) = spawn_service().await;
    let local_id = subscribe(&frontend, &mut first, 1, json!(["newHeads"]), "0xaaa").await;
    let mut sub = frontend.get_subscription(local_id).await.unwrap();

    first.close();
    assert_eq!(second.recv().await["id"], 1);

    // A duplicate subscribe, whose caller stops waiting, is rejected before the resubscription
    // is acknowledged.
    let abandoned = tokio::spawn(frontend.send(request("eth_subscribe", 2, json!(["newHeads"]))));
    assert_eq!(second.recv().await["id"], 2);
    abandoned.abort();
    assert!(within(abandoned).await.unwrap_err().is_cancelled());
    second.respond_err(2, -32600, "rejected");

    // The service has handled the error once it handled the response that follows it.
    let resp = tokio::spawn(frontend.send(request("eth_blockNumber", 3, json!([]))));
    assert_eq!(second.recv().await["method"], "eth_blockNumber");
    second.respond(3, json!("0x10"));
    within(resp).await.unwrap().unwrap();

    second.respond(1, json!("0xbbb"));
    second.notify("0xbbb", json!(1));
    assert_eq!(within(sub.recv()).await.unwrap().get(), "1");
}

#[tokio::test(start_paused = true)]
async fn rejected_resubscription_keeps_server_id_of_duplicate_subscribe() {
    let (frontend, _, [mut first, mut second]) = spawn_service().await;
    let local_id = subscribe(&frontend, &mut first, 1, json!(["newHeads"]), "0xaaa").await;
    let mut sub = frontend.get_subscription(local_id).await.unwrap();

    first.close();
    assert_eq!(second.recv().await["id"], 1);

    // A duplicate subscribe is acknowledged before the resubscription is rejected.
    let duplicate = tokio::spawn(frontend.send(request("eth_subscribe", 2, json!(["newHeads"]))));
    assert_eq!(second.recv().await["id"], 2);
    second.respond(2, json!("0xbbb"));
    within(duplicate).await.unwrap().unwrap();
    second.respond_err(1, -32600, "rejected");

    // The service has handled the error once it handled the response that follows it.
    let resp = tokio::spawn(frontend.send(request("eth_blockNumber", 3, json!([]))));
    assert_eq!(second.recv().await["method"], "eth_blockNumber");
    second.respond(3, json!("0x10"));
    within(resp).await.unwrap().unwrap();

    second.notify("0xbbb", json!(1));
    assert_eq!(within(sub.recv()).await.unwrap().get(), "1");
}

#[tokio::test(start_paused = true)]
async fn unsubscribe_during_resubscribe_keeps_service_alive() {
    let (frontend, _, [mut first, mut second]) = spawn_service().await;
    let local_id = subscribe(&frontend, &mut first, 1, json!(["newHeads"]), "0xaaa").await;
    first.notify("0xaaa", json!(1));
    drop(frontend.get_subscription(local_id).await.unwrap());

    first.close();
    let resub = second.recv().await;
    assert_eq!(resub["method"], "eth_subscribe");
    frontend.unsubscribe(local_id).unwrap();
    assert!(frontend.get_subscription(local_id).await.is_err());
    second.respond(resub["id"].as_u64().unwrap(), json!("0xbbb"));
    // The server subscription that the resubscription created is cancelled.
    let unsubscribe = second.recv().await;
    assert_eq!(unsubscribe["method"], "eth_unsubscribe");
    assert_eq!(unsubscribe["params"], json!(["0xbbb"]));

    let resp = tokio::spawn(frontend.send(request("eth_blockNumber", 2, json!([]))));
    assert_eq!(second.recv().await["method"], "eth_blockNumber");
    second.respond(2, json!("0x10"));
    assert_eq!(
        within(resp).await.unwrap().unwrap().payload.as_success().unwrap().get(),
        r#""0x10""#
    );
    assert!(frontend.get_subscription(local_id).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn exhausted_reconnects_shut_down_service() {
    let (mut frontend, connector, [mut backend]) = spawn_service().await;
    let resp = tokio::spawn(frontend.send(request("eth_blockNumber", 1, json!([]))));
    backend.recv().await;
    backend.close();

    let err = within(resp).await.unwrap().unwrap_err();
    assert_eq!(err.to_string(), "no backend left");
    assert_eq!(connector.reconnects.load(Ordering::SeqCst), MAX_RETRIES as usize);

    let err =
        std::future::poll_fn(|cx| tower::Service::poll_ready(&mut frontend, cx)).await.unwrap_err();
    assert!(err.as_transport_err().is_some_and(TransportErrorKind::is_backend_gone), "{err:?}");
}

#[tokio::test(start_paused = true)]
async fn subscription_response_carries_local_id() {
    let (frontend, _, [mut backend]) = spawn_service().await;
    let resp = tokio::spawn(frontend.send(request("eth_subscribe", 1, json!(["newHeads"]))));
    backend.recv().await;
    backend.respond(1, json!("0xaaa"));

    let resp = within(resp).await.unwrap().unwrap();
    assert_eq!(resp.id, Id::Number(1));
    let local_id: B256 = serde_json::from_str(resp.payload.as_success().unwrap().get()).unwrap();
    let mut sub = frontend.get_subscription(local_id).await.unwrap();
    assert_eq!(sub.local_id, local_id);

    backend.notify("0xbbb", json!(1));
    backend.notify("0xaaa", json!(2));
    assert_eq!(within(sub.recv()).await.unwrap().get(), "2");
    assert!(sub.is_empty());
}

#[tokio::test(start_paused = true)]
async fn identical_subscriptions_share_local_id() {
    let (frontend, _, [mut backend]) = spawn_service().await;
    let first = subscribe(&frontend, &mut backend, 1, json!(["newHeads"]), "0xaaa").await;
    let mut sub = frontend.get_subscription(first).await.unwrap();
    let second = subscribe(&frontend, &mut backend, 2, json!(["newHeads"]), "0xbbb").await;
    // The server subscription that the second one replaces is cancelled.
    let unsubscribe = backend.recv().await;
    assert_eq!(unsubscribe["method"], "eth_unsubscribe");
    assert_eq!(unsubscribe["params"], json!(["0xaaa"]));
    // A response with the routed server ID replaces nothing, so the next request that the
    // backend receives is a subscribe.
    subscribe(&frontend, &mut backend, 3, json!(["newHeads"]), "0xbbb").await;
    let other =
        subscribe(&frontend, &mut backend, 4, json!(["newPendingTransactions"]), "0xccc").await;
    assert_eq!(first, second);
    assert_ne!(first, other);

    backend.notify("0xbbb", json!(1));
    assert_eq!(within(sub.recv()).await.unwrap().get(), "1");
    assert!(sub.is_empty());
}

#[tokio::test(start_paused = true)]
async fn abandoned_subscribe_does_not_cancel_routed_server_id() {
    let (frontend, _, [mut backend]) = spawn_service().await;
    let address = "0x00000000000000000000000000000000000000aa";
    let params = json!(["logs", { "address": address }]);
    let local_id = subscribe(&frontend, &mut backend, 1, params, "0xaaa").await;
    let mut sub = frontend.get_subscription(local_id).await.unwrap();

    // The same filter in another spelling has another local ID. Its caller stops waiting.
    let params = json!(["logs", { "address": address.to_uppercase().replace('X', "x") }]);
    let abandoned = tokio::spawn(frontend.send(request("eth_subscribe", 2, params)));
    assert_eq!(backend.recv().await["id"], 2);
    abandoned.abort();
    assert!(within(abandoned).await.unwrap_err().is_cancelled());
    // The backend merges the two filters and repeats the server ID of the live subscription.
    backend.respond(2, json!("0xaaa"));

    // The service does not cancel it: the next request that the backend receives is this one.
    let resp = tokio::spawn(frontend.send(request("eth_blockNumber", 3, json!([]))));
    assert_eq!(backend.recv().await["method"], "eth_blockNumber");
    backend.respond(3, json!("0x10"));
    within(resp).await.unwrap().unwrap();
    backend.notify("0xaaa", json!(1));
    assert_eq!(within(sub.recv()).await.unwrap().get(), "1");

    // Two callers of one subscribe stop waiting, so the service cancels both server IDs, each
    // with its own request id.
    for id in [4, 5] {
        let abandoned =
            tokio::spawn(frontend.send(request("eth_subscribe", id, json!(["newHeads"]))));
        assert_eq!(backend.recv().await["id"], id);
        abandoned.abort();
        assert!(within(abandoned).await.unwrap_err().is_cancelled());
    }
    backend.respond(4, json!("0xbbb"));
    backend.respond(5, json!("0xccc"));
    let mut ids = Vec::new();
    for server_id in ["0xbbb", "0xccc"] {
        let unsubscribe = backend.recv().await;
        assert_eq!(unsubscribe["method"], "eth_unsubscribe");
        assert_eq!(unsubscribe["params"], json!([server_id]));
        ids.push(unsubscribe["id"].as_u64().unwrap());
    }
    assert_ne!(ids[0], ids[1]);
}

#[tokio::test(start_paused = true)]
async fn unsubscribe_sends_server_id_and_drops_subscription() {
    let (frontend, _, [mut backend]) = spawn_service().await;
    let local_id = subscribe(&frontend, &mut backend, 1, json!(["newHeads"]), "0xaaa").await;

    frontend.unsubscribe(local_id).unwrap();
    let unsubscribe = backend.recv().await;
    assert_eq!(unsubscribe["method"], "eth_unsubscribe");
    assert_eq!(unsubscribe["params"], json!(["0xaaa"]));
    assert!(frontend.get_subscription(local_id).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn unsubscribe_reply_does_not_resolve_unrelated_request() {
    let (frontend, _, [mut backend]) = spawn_service().await;
    let local_id = subscribe(&frontend, &mut backend, 0, json!(["newHeads"]), "0xaaa").await;
    let resp = tokio::spawn(frontend.send(request("eth_blockNumber", 1, json!([]))));
    backend.recv().await;

    frontend.unsubscribe(local_id).unwrap();
    let unsubscribe = backend.recv().await;
    backend.send(json!({ "jsonrpc": "2.0", "id": unsubscribe["id"], "result": true }));
    backend.respond(1, json!("0x10"));

    let resp = within(resp).await.unwrap().unwrap();
    assert_eq!(resp.payload.as_success().unwrap().get(), r#""0x10""#);
}

#[tokio::test(start_paused = true)]
async fn get_subscription_for_unknown_id_fails() {
    let (frontend, _, [_backend]) = spawn_service().await;
    let err = frontend.get_subscription(B256::repeat_byte(1)).await.unwrap_err();
    assert!(err.to_string().contains("subscription not found"), "{err:?}");
}

#[tokio::test(start_paused = true)]
async fn batch_is_split_and_reassembled_in_order() {
    let (frontend, _, [mut backend]) = spawn_service().await;
    let reqs = vec![request("eth_blockNumber", 1, json!([])), request("eth_chainId", 2, json!([]))];
    let expected: Vec<_> = reqs.iter().map(to_json).collect();

    let resp = tokio::spawn(frontend.send_packet(RequestPacket::Batch(reqs)));
    let mut dispatched = vec![backend.recv().await, backend.recv().await];
    dispatched.sort_by_key(|req| req["id"].as_u64());
    assert_eq!(dispatched, expected);

    backend.send(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "error": { "code": -32601, "message": "method not found" },
    }));
    backend.respond(1, json!("0x10"));

    let ResponsePacket::Batch(resps) = within(resp).await.unwrap().unwrap() else {
        panic!("expected a batch response");
    };
    assert_eq!(resps.len(), 2);
    assert_eq!(resps[0].id, Id::Number(1));
    assert_eq!(resps[0].payload.as_success().unwrap().get(), r#""0x10""#);
    assert_eq!(resps[1].id, Id::Number(2));
    assert_eq!(resps[1].payload.as_error().unwrap().code, -32601);
}

#[tokio::test(start_paused = true)]
async fn reconnect_stops_once_frontends_are_dropped() {
    let connector = MockConnect::default();
    let (handle, interface) = ConnectionHandle::new();
    connector.backends.lock().unwrap().push_back(handle.with_max_retries(u32::MAX));
    let frontend = connector.clone().into_service().await.unwrap();

    Backend(interface).close();
    tokio::time::sleep(Duration::from_secs(60)).await;
    let reconnects = connector.reconnects.load(Ordering::SeqCst);
    assert!(reconnects > 0);

    drop(frontend);
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(connector.reconnects.load(Ordering::SeqCst), reconnects);
}

#[tokio::test(start_paused = true)]
async fn backends_dying_without_answering_exhaust_health_budget() {
    let (frontend, connector, backends) = spawn_service_with::<3>(2).await;
    let resp = tokio::spawn(frontend.send(request("eth_blockNumber", 1, json!([]))));

    let mut deaths = Vec::new();
    for mut backend in backends {
        assert_eq!(backend.recv().await["id"], 1);
        // Notifications are no progress.
        backend.notify("0xaaa", json!(1));
        deaths.push(Instant::now());
        backend.close();
    }

    let err = within(resp).await.unwrap().unwrap_err();
    assert_eq!(
        err.to_string(),
        "3 consecutive backend connections closed without answering a request"
    );
    assert_eq!(connector.reconnects.load(Ordering::SeqCst), 2);
    // Connecting succeeded every time, yet the second replacement waited for the retry interval.
    assert_eq!(deaths[1] - deaths[0], Duration::ZERO);
    assert_eq!(deaths[2] - deaths[1], Duration::from_secs(3));
}

#[tokio::test(start_paused = true)]
async fn idle_backend_deaths_do_not_exhaust_health_budget() {
    let (frontend, connector, [first, second, third, fourth, mut last]) =
        spawn_service_with(2).await;
    let start = Instant::now();
    for backend in [first, second, third, fourth] {
        backend.close();
    }

    probe(&frontend, &mut last, 1).await;
    assert_eq!(connector.reconnects.load(Ordering::SeqCst), 4);
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn idle_backend_death_after_unanswered_request_backs_off() {
    let (frontend, _, [first, second, third, fourth, idle, mut last]) =
        spawn_service_with(10).await;
    let resp = tokio::spawn(frontend.send(request("eth_blockNumber", 1, json!([]))));
    for mut backend in [first, second, third, fourth] {
        assert_eq!(backend.recv().await["id"], 1);
        backend.close();
    }
    // The request used up its replays, so nothing is pending on the next backend.
    within(resp).await.unwrap().unwrap_err();

    let start = Instant::now();
    idle.close();
    probe(&frontend, &mut last, 2).await;
    // Four unanswered backends double the retry interval of 3 seconds twice.
    assert_eq!(start.elapsed(), Duration::from_secs(12));
}

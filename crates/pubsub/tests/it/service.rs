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

    fn respond(&self, id: impl Into<Value>, result: Value) {
        let id = id.into();
        self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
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
    let connector = MockConnect::default();
    let backends = std::array::from_fn(|_| {
        let (handle, interface) = ConnectionHandle::new();
        connector.backends.lock().unwrap().push_back(handle.with_max_retries(MAX_RETRIES));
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
    let local_id = subscribe(&frontend, &mut first, 1, json!(["newHeads"]), "0xaaa").await;
    let resub_id = format!("resubscribe-{local_id}");
    let mut expected = to_json(&request("eth_subscribe", 1, json!(["newHeads"])));
    expected["id"] = json!(resub_id);
    let mut sub = frontend.get_subscription(local_id).await.unwrap();
    first.notify("0xaaa", json!(1));
    assert_eq!(within(sub.recv()).await.unwrap().get(), "1");

    first.close();
    assert_eq!(second.recv().await, expected);
    second.notify("0xaaa", json!(2));
    second.respond(resub_id, json!("0xbbb"));
    second.notify("0xaaa", json!(3));
    second.notify("0xbbb", json!(4));

    assert_eq!(within(sub.recv()).await.unwrap().get(), "4");
    assert!(sub.is_empty());
    assert!(frontend.get_subscription(local_id).await.unwrap().same_channel(&sub));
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
    second.respond(resub["id"].clone(), json!("0xbbb"));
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
async fn duplicate_in_flight_id_is_rejected() {
    let (frontend, _, [mut backend]) = spawn_service().await;
    let first = tokio::spawn(frontend.send(request("eth_getBalance", 0, json!(["0xaa"]))));
    assert_eq!(backend.recv().await["params"], json!(["0xaa"]));

    let err = within(frontend.send(request("eth_getBalance", 0, json!(["0xbb"])))).await;
    assert_eq!(err.unwrap_err().to_string(), "request id is already in flight");

    // The rejected request never reached the backend.
    let _next = tokio::spawn(frontend.send(request("eth_getBalance", 1, json!(["0xcc"]))));
    assert_eq!(backend.recv().await["params"], json!(["0xcc"]));

    backend.respond(0, json!("0x64"));
    let resp = within(first).await.unwrap().unwrap();
    assert_eq!(resp.payload.as_success().unwrap().get(), r#""0x64""#);

    // The ID stays reserved after its caller stops waiting, until the server answers it.
    let cancelled = tokio::spawn(frontend.send(request("eth_getBalance", 2, json!(["0xdd"]))));
    assert_eq!(backend.recv().await["params"], json!(["0xdd"]));
    cancelled.abort();
    assert!(within(cancelled).await.unwrap_err().is_cancelled());
    let err = within(frontend.send(request("eth_getBalance", 2, json!(["0xee"])))).await;
    assert_eq!(err.unwrap_err().to_string(), "request id is already in flight");

    backend.respond(2, json!("0x1"));
    let reused = tokio::spawn(frontend.send(request("eth_getBalance", 2, json!(["0xee"]))));
    assert_eq!(backend.recv().await["params"], json!(["0xee"]));
    backend.respond(2, json!("0x2"));
    let resp = within(reused).await.unwrap().unwrap();
    assert_eq!(resp.payload.as_success().unwrap().get(), r#""0x2""#);
}

#[tokio::test(start_paused = true)]
async fn service_ids_are_reserved_across_reconnects() {
    let (frontend, _, [mut first, mut second, mut third]) = spawn_service().await;
    let local_id = subscribe(&frontend, &mut first, 1, json!(["newHeads"]), "0xaaa").await;
    let mut sub = frontend.get_subscription(local_id).await.unwrap();

    for prefix in ["resubscribe-", "unsubscribe-"] {
        let id = Id::String(format!("{prefix}{local_id}"));
        let req = Request::new("eth_blockNumber", id, ()).serialize().unwrap();
        let err = within(frontend.send(req)).await.unwrap_err();
        assert_eq!(err.to_string(), "request id is reserved for pubsub");
    }

    first.close();
    let resub = second.recv().await;
    assert_eq!(resub["id"], format!("resubscribe-{local_id}"));
    second.close(); // Disconnect before the resubscription is acknowledged.
    assert_eq!(third.recv().await, resub);
    third.respond(resub["id"].clone(), json!("0xbbb"));
    third.notify("0xbbb", json!(42));
    assert_eq!(within(sub.recv()).await.unwrap().get(), "42");

    let req =
        Request::new("eth_blockNumber", Id::String("client-id".into()), ()).serialize().unwrap();
    let resp = tokio::spawn(frontend.send(req));
    assert_eq!(third.recv().await["id"], "client-id");
    third.respond("client-id", json!("0xff"));
    assert_eq!(within(resp).await.unwrap().unwrap().id, Id::String("client-id".into()));
}

#[tokio::test(start_paused = true)]
async fn resubscription_does_not_replace_pending_request_with_same_id() {
    let (frontend, _, [mut first, mut second]) = spawn_service().await;
    let local_id = subscribe(&frontend, &mut first, 0, json!(["newHeads"]), "0xaaa").await;
    let mut sub = frontend.get_subscription(local_id).await.unwrap();
    // Another client on the same frontend reuses id 0 after the subscribe completed.
    let resp = tokio::spawn(frontend.send(request("eth_getBalance", 0, json!(["0xbb"]))));
    assert_eq!(first.recv().await["method"], "eth_getBalance");

    first.close();
    assert_eq!(second.recv().await["method"], "eth_getBalance");
    let resub = second.recv().await;
    assert_eq!(resub["method"], "eth_subscribe");
    second.respond(0, json!("0x64"));
    second.respond(resub["id"].clone(), json!("0xbbb"));

    let resp = within(resp).await.unwrap().unwrap();
    assert_eq!(resp.payload.as_success().unwrap().get(), r#""0x64""#);
    second.notify("0x64", json!(1));
    second.notify("0xbbb", json!(2));
    assert_eq!(within(sub.recv()).await.unwrap().get(), "2");
    assert!(sub.is_empty());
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
async fn abandoned_subscribe_keeps_server_id_for_identical_in_flight_subscribe() {
    let (frontend, _, [mut backend]) = spawn_service().await;
    // A backend that merges identical subscriptions acknowledges both with one server ID, then
    // a backend that does not merge them acknowledges each with its own server ID. With three
    // identical subscribes, the last response repeats the first server ID or brings a new one.
    for (id, abandoned, routed) in [
        (1, &["0xaaa"][..], "0xaaa"),
        (4, &["0xbbb"], "0xccc"),
        (7, &["0xddd", "0xeee"], "0xddd"),
        (11, &["0xfff", "0x111"], "0x222"),
    ] {
        // The first callers stop waiting while an identical subscribe is in flight.
        let live = id + abandoned.len() as u64;
        for id in id..live {
            let caller =
                tokio::spawn(frontend.send(request("eth_subscribe", id, json!(["newHeads"]))));
            assert_eq!(backend.recv().await["id"], id);
            caller.abort();
            assert!(within(caller).await.unwrap_err().is_cancelled());
        }
        let resp = tokio::spawn(frontend.send(request("eth_subscribe", live, json!(["newHeads"]))));
        assert_eq!(backend.recv().await["id"], live);

        for (id, server_id) in (id..).zip(abandoned) {
            backend.respond(id, json!(server_id));
        }
        // The service cancels no server ID while the last subscribe is in flight: the next
        // request that the backend receives is this one.
        let probe = tokio::spawn(frontend.send(request("eth_blockNumber", live + 1, json!([]))));
        assert_eq!(backend.recv().await["method"], "eth_blockNumber");
        backend.respond(live + 1, json!("0x10"));
        within(probe).await.unwrap().unwrap();

        backend.respond(live, json!(routed));
        let resp = within(resp).await.unwrap().unwrap();
        let local_id = serde_json::from_str(resp.payload.as_success().unwrap().get()).unwrap();
        let mut sub = frontend.get_subscription(local_id).await.unwrap();

        // The last response decides: the service cancels each kept server ID that the last
        // subscribe did not get.
        for server_id in abandoned.iter().filter(|server_id| **server_id != routed) {
            let unsubscribe = backend.recv().await;
            assert_eq!(unsubscribe["method"], "eth_unsubscribe");
            assert_eq!(unsubscribe["params"], json!([server_id]));
        }
        backend.notify(routed, json!(id));
        assert_eq!(within(sub.recv()).await.unwrap().get(), id.to_string());

        // The last holder cancels the routed server ID. The backend receives no other cancel:
        // the next request that it receives is a subscribe.
        frontend.unsubscribe(local_id).unwrap();
        let unsubscribe = backend.recv().await;
        assert_eq!(unsubscribe["method"], "eth_unsubscribe");
        assert_eq!(unsubscribe["params"], json!([routed]));
    }

    // Both callers stop waiting, so the service cancels both server IDs.
    for id in [15, 16] {
        let abandoned =
            tokio::spawn(frontend.send(request("eth_subscribe", id, json!(["newHeads"]))));
        assert_eq!(backend.recv().await["id"], id);
        abandoned.abort();
        assert!(within(abandoned).await.unwrap_err().is_cancelled());
    }
    backend.respond(15, json!("0x333"));
    backend.respond(16, json!("0x444"));
    for server_id in ["0x333", "0x444"] {
        let unsubscribe = backend.recv().await;
        assert_eq!(unsubscribe["method"], "eth_unsubscribe");
        assert_eq!(unsubscribe["params"], json!([server_id]));
    }

    // A failed subscribe is a last response too: the service then cancels the kept server ID.
    let abandoned = tokio::spawn(frontend.send(request("eth_subscribe", 17, json!(["newHeads"]))));
    assert_eq!(backend.recv().await["id"], 17);
    abandoned.abort();
    assert!(within(abandoned).await.unwrap_err().is_cancelled());
    let failed = tokio::spawn(frontend.send(request("eth_subscribe", 18, json!(["newHeads"]))));
    assert_eq!(backend.recv().await["id"], 18);
    backend.respond(17, json!("0x555"));
    backend
        .send(json!({ "jsonrpc": "2.0", "id": 18, "error": { "code": -32000, "message": "no" } }));
    assert!(within(failed).await.unwrap().unwrap().payload.is_error());
    let unsubscribe = backend.recv().await;
    assert_eq!(unsubscribe["method"], "eth_unsubscribe");
    assert_eq!(unsubscribe["params"], json!(["0x555"]));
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

    // The same holds while the other spelling is still in flight and routes nothing yet.
    let address = "0x00000000000000000000000000000000000000bb";
    let abandoned = tokio::spawn(frontend.send(request(
        "eth_subscribe",
        4,
        json!(["logs", { "address": address }]),
    )));
    assert_eq!(backend.recv().await["id"], 4);
    abandoned.abort();
    assert!(within(abandoned).await.unwrap_err().is_cancelled());
    let params = json!(["logs", { "address": address.to_uppercase().replace('X', "x") }]);
    let live = tokio::spawn(frontend.send(request("eth_subscribe", 5, params)));
    assert_eq!(backend.recv().await["id"], 5);
    backend.respond(4, json!("0xbbb"));
    backend.respond(5, json!("0xbbb"));
    let resp = within(live).await.unwrap().unwrap();
    let local_id = serde_json::from_str(resp.payload.as_success().unwrap().get()).unwrap();
    let mut sub = frontend.get_subscription(local_id).await.unwrap();

    let resp = tokio::spawn(frontend.send(request("eth_blockNumber", 6, json!([]))));
    assert_eq!(backend.recv().await["method"], "eth_blockNumber");
    backend.respond(6, json!("0x10"));
    within(resp).await.unwrap().unwrap();
    backend.notify("0xbbb", json!(2));
    assert_eq!(within(sub.recv()).await.unwrap().get(), "2");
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

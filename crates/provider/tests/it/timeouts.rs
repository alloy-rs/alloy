use alloy_eips::BlockId;
use alloy_provider::{Provider, ProviderBuilder};
use alloy_rpc_client::{ConnectionConfig, RpcClient};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;

/// Spawns a server that accepts connections, and WS handshakes if `ws`, but never answers.
async fn silent_server(ws: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut tcp, mut open) = (Vec::new(), Vec::new());
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            if ws {
                open.push(tokio_tungstenite::accept_async(stream).await.unwrap());
            } else {
                tcp.push(stream);
            }
        }
    });
    format!("{}://{addr}", if ws { "ws" } else { "http" })
}

#[tokio::test]
async fn request_timeouts_apply_to_every_transport() {
    const DEFAULT: Duration = Duration::from_millis(500);
    const OWN: Duration = Duration::from_millis(100);

    for ws in [false, true] {
        let config = ConnectionConfig::new().with_request_timeout(DEFAULT);
        let client =
            RpcClient::builder().connect_with_config(&silent_server(ws).await, config).await;
        let provider =
            ProviderBuilder::new().disable_recommended_fillers().connect_client(client.unwrap());

        let receipts = || provider.get_block_receipts(BlockId::latest());

        let start = Instant::now();
        receipts().await.unwrap_err();
        assert!(start.elapsed() >= DEFAULT);

        let start = Instant::now();
        receipts().with_timeout(Some(OWN)).unwrap().await.unwrap_err();
        assert!(start.elapsed() < DEFAULT);

        let unbounded = receipts().with_timeout(None).unwrap();
        assert!(tokio::time::timeout(DEFAULT * 2, unbounded).await.is_err());
    }
}

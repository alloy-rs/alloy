use alloy_eips::BlockId;
use alloy_provider::{Provider, ProviderBuilder};
use alloy_rpc_client::RpcClient;
use alloy_transport::layers::TimeoutLayer;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;

async fn silent_server(ws: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut tcp_streams, mut ws_streams) = (Vec::new(), Vec::new());
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            if ws {
                ws_streams.push(tokio_tungstenite::accept_async(stream).await.unwrap());
            } else {
                tcp_streams.push(stream);
            }
        }
    });
    format!("{}://{addr}", if ws { "ws" } else { "http" })
}

#[tokio::test]
async fn timeout_layer_applies_to_every_transport() {
    const TIMEOUT: Duration = Duration::from_millis(200);

    for ws in [false, true] {
        let client = RpcClient::builder()
            .layer(TimeoutLayer::new(TIMEOUT))
            .connect(&silent_server(ws).await)
            .await
            .unwrap();
        let provider = ProviderBuilder::new().disable_recommended_fillers().connect_client(client);

        let start = Instant::now();
        let err = provider.get_block_receipts(BlockId::latest()).await.unwrap_err();
        assert!(err.as_transport_err().is_some_and(|kind| kind.is_timeout()), "{err}");
        assert!(start.elapsed() >= TIMEOUT);

        if ws {
            let err = provider.subscribe_blocks().await.unwrap_err();
            assert!(err.as_transport_err().is_some_and(|kind| kind.is_timeout()), "{err}");
        }
    }
}

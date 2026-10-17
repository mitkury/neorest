#![cfg(all(feature = "webtransport", feature = "client"))]
use neorest::{
    Envelope, Message, Router, Value, json,
    webtransport::{Client, read_frame, write_frame},
};
use std::{collections::BTreeMap, time::Duration};
use tokio::{io::AsyncWriteExt, time::timeout};
use wtransport::{ClientConfig, Endpoint, Identity, ServerConfig};

#[tokio::test]
async fn framing_handles_fragmentation_coalescing_and_rejects_oversized_headers() {
    let (mut writer, mut reader) = tokio::io::duplex(16);
    let task = tokio::spawn(async move {
        for id in 0..2 {
            let bytes = serde_json::to_vec(&Envelope {
                id,
                msg: Message::Ping,
            })
            .unwrap();
            write_frame(&mut writer, &bytes, 128).await.unwrap();
        }
        writer.write_u32(u32::MAX).await.unwrap();
    });
    assert_eq!(read_frame(&mut reader, 128).await.unwrap().id, 0);
    assert_eq!(read_frame(&mut reader, 128).await.unwrap().id, 1);
    assert_eq!(read_frame(&mut reader, 128).await.unwrap_err().status, 413);
    task.await.unwrap();
}

#[tokio::test]
async fn real_quic_uses_http_identity_single_use_ticket_and_shared_subscriptions() {
    timeout(Duration::from_secs(15), async {
        let server = Router::new()
            .authenticate(|headers| async move {
                if headers.get("authorization").is_some_and(|v| v == "alice") {
                    Ok(json!({"id":"alice"}))
                } else {
                    Err(neorest::Error::new(401, "Login required"))
                }
            })
            .get("/who", |r| async move { Ok(r.identity.unwrap()) })
            .build();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = server.axum();
        let http_task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let identity = Identity::self_signed(["localhost", "127.0.0.1"]).unwrap();
        let hash = identity.certificate_chain().as_slice()[0].hash();
        let endpoint = Endpoint::server(
            ServerConfig::builder()
                .with_bind_address("127.0.0.1:0".parse().unwrap())
                .with_identity(identity)
                .build(),
        )
        .unwrap();
        let address = endpoint.local_addr().unwrap();
        let wt_server = server.clone();
        let wt_task = tokio::spawn(async move {
            wt_server.serve_webtransport(endpoint).await;
        });
        let secret = "f".repeat(64);
        let bootstrap: Value = reqwest::Client::new()
            .get(format!("{base}/.neorest?secret={secret}"))
            .header("authorization", "alice")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let url = format!(
            "https://{address}/.neorest?secret={secret}&clientId={}&upgradeToken={}",
            bootstrap["clientId"].as_str().unwrap(),
            bootstrap["upgradeToken"].as_str().unwrap()
        );
        let endpoint = Endpoint::client(
            ClientConfig::builder()
                .with_bind_default()
                .with_server_certificate_hashes([hash])
                .build(),
        )
        .unwrap();
        let mut client = Client::connect(&endpoint, &url, 1024 * 1024).await.unwrap();
        client
            .send(&Envelope {
                id: 1,
                msg: Message::Route {
                    verb: "GET".into(),
                    route: "/who".into(),
                    data: Value::Null,
                    headers: BTreeMap::new(),
                },
            })
            .await
            .unwrap();
        match client.recv().await.unwrap().msg {
            Message::Response { status, data, .. } => {
                assert_eq!(status, 200);
                assert_eq!(data, json!({"id":"alice"}));
            }
            _ => panic!("expected response"),
        }
        assert!(Client::connect(&endpoint, &url, 1024).await.is_err());
        client
            .send(&Envelope {
                id: 2,
                msg: Message::Subscribe {
                    route: "/events".into(),
                },
            })
            .await
            .unwrap();
        client.recv().await.unwrap();
        server
            .broadcast("/events", "UPDATE", json!(7), None)
            .await
            .unwrap();
        match client.recv().await.unwrap().msg {
            Message::Route { data, .. } => assert_eq!(data, 7),
            _ => panic!("expected event"),
        }
        server.shutdown();
        wt_task.await.unwrap();
        http_task.abort();
    })
    .await
    .unwrap();
}

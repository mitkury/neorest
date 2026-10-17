#![cfg(all(feature = "webrtc", feature = "client"))]
use neorest::{
    Error, Method, Router,
    client::{Client, Options},
    json,
    live::{
        LiveRoute,
        webrtc::{
            api::{APIBuilder, media_engine::MediaEngine},
            peer_connection::{
                configuration::RTCConfiguration, sdp::session_description::RTCSessionDescription,
            },
        },
    },
};
use std::{sync::Arc, time::Duration};
use tokio::time::timeout;

#[tokio::test]
async fn native_webrtc_data_channel_and_live_ownership() {
    timeout(Duration::from_secs(15), async {
        let live = LiveRoute::new().authorize(|_, path| async move { if path.ends_with("denied") { Err(Error::forbidden()) } else { Ok(()) } })
            .open(|ctx| async move {
                ctx.peer.on_data_channel(Box::new(|channel| Box::pin(async move {
                    let weak = Arc::downgrade(&channel);
                    channel.on_message(Box::new(move |message| {
                        let channel = weak.upgrade();
                        Box::pin(async move { if let Some(channel) = channel { channel.send(&message.data).await.unwrap(); } })
                    }));
                })));
                Ok(())
            });
        let server = Router::new().live("/live/{id}", live).build();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = server.axum(); let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let client = Client::connect(&base, Options::default()).await.unwrap();
        let stranger = Client::connect(&base, Options::default()).await.unwrap();
        assert_eq!(client.request(Method::Live, "/live/denied", json!({"action":"join"})).await.unwrap_err().status, 403);
        let join = client.request(Method::Live, "/live/a", json!({"action":"join"})).await.unwrap();
        assert_eq!(stranger.request(Method::Live, "/live/a", json!({"action":"join"})).await.unwrap_err().status, 409);
        assert_eq!(stranger.request(Method::Live, "/live/a", json!({"action":"leave"})).await.unwrap_err().status, 403);
        let mut media = MediaEngine::default(); media.register_default_codecs().unwrap();
        let peer = APIBuilder::new().with_media_engine(media).build().new_peer_connection(RTCConfiguration::default()).await.unwrap();
        let channel = peer.create_data_channel("events", None).await.unwrap();
        let (opened, mut open) = tokio::sync::mpsc::channel(1);
        channel.on_open(Box::new(move || Box::pin(async move { opened.send(()).await.unwrap(); })));
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        channel.on_message(Box::new(move |message| { let tx = tx.clone(); Box::pin(async move { tx.send(message.data).await.unwrap(); }) }));
        let mut gathering = peer.gathering_complete_promise().await;
        peer.set_local_description(peer.create_offer(None).await.unwrap()).await.unwrap();
        gathering.recv().await;
        let offer = peer.local_description().await.unwrap();
        let mut events = client.events();
        let signal = json!({"action":"signal","sessionId":join["sessionId"],"targetParticipantId":join["peers"][0]["participantId"],
            "attemptId":"one","sequence":0,"signal":{"type":"description","description":{"type":"offer","sdp":offer.sdp}}});
        client.request(Method::Live, "/live/a", signal.clone()).await.unwrap();
        let answer = events.recv().await.unwrap();
        assert_eq!(answer.data["signal"]["type"], "description");
        let sdp = answer.data["signal"]["description"]["sdp"].as_str().unwrap().to_string();
        peer.set_remote_description(RTCSessionDescription::answer(sdp).unwrap()).await.unwrap();
        open.recv().await.unwrap();
        channel.send_text("hello").await.unwrap();
        assert_eq!(&rx.recv().await.unwrap()[..], b"hello");
        client.request(Method::Live, "/live/a", signal).await.unwrap();
        client.request(Method::Live, "/live/a", json!({"action":"leave","sessionId":join["sessionId"]})).await.unwrap();
        let next = client.request(Method::Live, "/live/a", json!({"action":"join"})).await.unwrap();
        assert_ne!(join["sessionId"], next["sessionId"]);
        // The previous supervisor must not remove the replacement session.
        tokio::time::sleep(Duration::from_millis(30)).await;
        let again = client.request(Method::Live, "/live/a", json!({"action":"join"})).await.unwrap();
        assert_eq!(next["sessionId"], again["sessionId"]);
        peer.close().await.unwrap();
        server.shutdown(); task.abort();
    }).await.unwrap();
}

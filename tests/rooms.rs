#![cfg(feature = "client")]
use neorest::{
    LiveRoom, Method, Router,
    client::{Client, Options},
    json,
};
use std::time::Duration;

#[tokio::test]
async fn two_party_rooms_enforce_membership_order_and_cleanup() {
    let server = Router::new()
        .live_room("/calls/{id}", LiveRoom::new())
        .build();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = server.axum();
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let first = Client::connect(&base, Options::default()).await.unwrap();
    let second = Client::connect(&base, Options::default()).await.unwrap();
    let third = Client::connect(&base, Options::default()).await.unwrap();
    let mut events = first.events();
    let one = first
        .request(Method::Live, "/calls/a", json!({"action":"join"}))
        .await
        .unwrap();
    assert_eq!(one["peers"], json!([]));
    let two = second
        .request(Method::Live, "/calls/a", json!({"action":"join"}))
        .await
        .unwrap();
    assert_eq!(one["sessionId"], two["sessionId"]);
    assert_eq!(two["peers"][0]["offerer"], true);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap()
            .data["action"],
        "peer-joined"
    );
    assert_eq!(
        third
            .request(Method::Live, "/calls/a", json!({"action":"join"}))
            .await
            .unwrap_err()
            .status,
        409
    );
    let signal = json!({"action":"signal","sessionId":two["sessionId"],"targetParticipantId":one["participantId"],
        "attemptId":"attempt","sequence":0,"signal":{"type":"description","description":{"type":"offer","sdp":"test"}}});
    assert_eq!(
        third
            .request(Method::Live, "/calls/a", signal.clone())
            .await
            .unwrap_err()
            .status,
        403
    );
    second
        .request(Method::Live, "/calls/a", signal.clone())
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap()
            .data["action"],
        "signal"
    );
    second
        .request(Method::Live, "/calls/a", signal.clone())
        .await
        .unwrap();
    assert!(events.try_recv().is_err());
    let mut skipped = signal;
    skipped["sequence"] = json!(2);
    assert_eq!(
        second
            .request(Method::Live, "/calls/a", skipped)
            .await
            .unwrap_err()
            .status,
        409
    );
    second
        .request(Method::Live, "/calls/a", json!({"action":"leave"}))
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap()
            .data["action"],
        "peer-left"
    );
    third
        .request(Method::Live, "/calls/a", json!({"action":"join"}))
        .await
        .unwrap();
    server.shutdown();
    task.abort();
}

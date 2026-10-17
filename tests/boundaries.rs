use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use neorest::{Config, Error, Router, Server, Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tower::ServiceExt;

async fn call(
    server: &Server,
    method: &str,
    path: &str,
    body: impl Into<Body>,
) -> (StatusCode, Value) {
    let response = server
        .axum()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .body(body.into())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let data = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, data)
}

async fn connect(server: &Server) -> String {
    let (status, data) = call(server, "GET", "/.neorest", Body::empty()).await;
    assert_eq!(status, 200);
    format!(
        "/.neorest?clientId={}&secret={}",
        data["clientId"].as_str().unwrap(),
        data["secret"].as_str().unwrap()
    )
}

async fn message(server: &Server, path: &str, id: i64, msg: Value) -> (StatusCode, Value) {
    call(server, "POST", path, json!({"id":id,"msg":msg}).to_string()).await
}

#[tokio::test]
async fn callback_panics_are_500_responses_and_leave_the_connection_usable() {
    let server = Router::new()
        .get(
            "/panic-before-future",
            |_| -> std::future::Ready<neorest::Result<Value>> { panic!("private detail") },
        )
        .get("/panic-in-future", |_| async {
            panic!("private detail");
            #[allow(unreachable_code)]
            Ok(Value::Null)
        })
        .get("/ok", |_| async { Ok(json!("ok")) })
        .topic("/private", |_| async {
            panic!("private policy detail");
            #[allow(unreachable_code)]
            Ok(())
        })
        .build();
    let connection = connect(&server).await;
    for (id, path) in ["/panic-before-future", "/panic-in-future"]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            call(&server, "GET", path, Body::empty()).await,
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error":"Internal server error"})
            )
        );
        let (status, reply) = message(
            &server,
            &connection,
            id as i64,
            json!({"type":"route","verb":"GET","route":path}),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(reply["msg"]["status"], 500);
        assert_eq!(reply["msg"]["data"], "Internal server error");
    }
    let (_, reply) = message(
        &server,
        &connection,
        3,
        json!({"type":"on","route":"/private"}),
    )
    .await;
    assert_eq!(reply["msg"]["status"], 500);
    assert_eq!(
        server
            .broadcast("/private", "UPDATE", Value::Null, None)
            .await
            .unwrap(),
        0
    );
    let (_, reply) = message(
        &server,
        &connection,
        4,
        json!({"type":"route","verb":"GET","route":"/ok"}),
    )
    .await;
    assert_eq!(reply["msg"]["data"], "ok");
    server.shutdown();
}

#[tokio::test]
async fn failing_authentication_never_allocates_a_session() {
    let panicking = Router::new()
        .authenticate(|_| async {
            panic!("secret credential");
            #[allow(unreachable_code)]
            Ok(Value::Null)
        })
        .build();
    assert_eq!(
        call(&panicking, "GET", "/.neorest", Body::empty()).await,
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error":"Internal server error"})
        )
    );
    assert_eq!(panicking.connection_count(), 0);
    panicking.shutdown();

    let stalled = Router::new()
        .config(Config {
            request_timeout: Duration::from_millis(20),
            ..Config::default()
        })
        .authenticate(|_| std::future::pending())
        .build();
    assert_eq!(
        call(&stalled, "GET", "/.neorest", Body::empty()).await.0,
        408
    );
    assert_eq!(stalled.connection_count(), 0);
    stalled.shutdown();
}

#[tokio::test]
async fn malformed_messages_and_fire_and_forget_do_not_corrupt_the_session() {
    let writes = Arc::new(AtomicUsize::new(0));
    let count = writes.clone();
    let server = Router::new()
        .post("/write", move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            async { Ok(Value::Null) }
        })
        .build();
    let connection = connect(&server).await;
    for body in [
        "{",
        "null",
        "[]",
        r#"{"id":0,"msg":{"type":"unknown"}}"#,
        r#"{"id":1.5,"msg":{"type":"ping"}}"#,
    ] {
        assert_eq!(call(&server, "POST", &connection, body).await.0, 400);
    }
    for id in [-2, 9_007_199_254_740_992] {
        assert_eq!(
            message(&server, &connection, id, json!({"type":"ping"}))
                .await
                .0,
            400
        );
    }
    assert_eq!(
        message(
            &server,
            &connection,
            -1,
            json!({"type":"route","verb":"POST","route":"/write"})
        )
        .await
        .0,
        204
    );
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    let (_, reply) = message(
        &server,
        &connection,
        0,
        json!({"type":"route","verb":"GET","route":"/write","headers":{"bad header":"value"}}),
    )
    .await;
    assert_eq!(reply["msg"]["status"], 400);
    let (_, reply) = message(&server, &connection, 1, json!({"type":"ping"})).await;
    assert_eq!(reply["msg"]["data"], "pong");
    server.shutdown();
    assert_eq!(server.connection_count(), 0);
    assert_eq!(
        call(&server, "GET", "/.neorest", Body::empty()).await.0,
        503
    );
    assert_eq!(
        message(&server, &connection, 2, json!({"type":"ping"}))
            .await
            .0,
        503
    );
}

#[tokio::test]
async fn metadata_overflow_rolls_back_and_unsubscribe_releases_capacity() {
    let server = Router::new()
        .config(Config {
            max_message_bytes: 512,
            max_subscriptions: 1,
            ..Config::default()
        })
        .get("/metadata", |r| async move {
            Ok(json!(r.connection.unwrap().metadata()))
        })
        .build();
    let connection = connect(&server).await;
    let (_, reply) = message(
        &server,
        &connection,
        0,
        json!({"type":"set","key":"a","value":"x".repeat(250)}),
    )
    .await;
    assert_eq!(reply["msg"]["status"], 200);
    let (_, reply) = message(
        &server,
        &connection,
        1,
        json!({"type":"set","key":"b","value":"y".repeat(250)}),
    )
    .await;
    assert_eq!(reply["msg"]["status"], 413);
    let (_, reply) = message(
        &server,
        &connection,
        2,
        json!({"type":"route","verb":"GET","route":"/metadata"}),
    )
    .await;
    assert_eq!(reply["msg"]["data"], json!({"a":"x".repeat(250)}));
    for (id, msg, expected) in [
        (3, json!({"type":"on","route":"/a"}), 200),
        (4, json!({"type":"on","route":"/a"}), 200),
        (5, json!({"type":"on","route":"/b"}), 429),
        (6, json!({"type":"off","route":"/a"}), 200),
        (7, json!({"type":"on","route":"/b"}), 200),
    ] {
        assert_eq!(
            message(&server, &connection, id, msg).await.1["msg"]["status"],
            expected
        );
    }
    assert_eq!(
        server
            .broadcast("/a", "POST", Value::Null, None)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        server
            .broadcast("/b", "POST", Value::Null, None)
            .await
            .unwrap(),
        1
    );
    server.shutdown();
}

#[tokio::test]
async fn invalid_error_status_does_not_panic_http_response_conversion() {
    let server = Router::new()
        .get("/error", |_| async {
            Err::<Value, _>(Error {
                status: 0,
                message: "failure".into(),
            })
        })
        .build();
    assert_eq!(call(&server, "GET", "/error", Body::empty()).await.0, 500);
    server.shutdown();
}

#[tokio::test]
async fn shutdown_cancels_an_in_flight_http_handler() {
    let started = Arc::new(tokio::sync::Notify::new());
    let entered = started.clone();
    let server = Router::new()
        .get("/wait", move |_| {
            entered.notify_one();
            std::future::pending::<neorest::Result<Value>>()
        })
        .build();
    let running = server.clone();
    let request = tokio::spawn(async move { call(&running, "GET", "/wait", Body::empty()).await });
    tokio::time::timeout(Duration::from_secs(1), started.notified())
        .await
        .unwrap();
    server.shutdown();
    let (status, _) = tokio::time::timeout(Duration::from_secs(1), request)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status, 503);
}

#[tokio::test]
async fn concurrent_http_polls_do_not_steal_each_others_events() {
    let server = Router::new().build();
    let connection = connect(&server).await;
    message(
        &server,
        &connection,
        0,
        json!({"type":"on","route":"/events"}),
    )
    .await;
    let path = format!("{connection}&poll=true");
    let first = call(&server, "GET", &path, Body::empty());
    tokio::pin!(first);
    assert!(futures_util::poll!(first.as_mut()).is_pending());
    assert_eq!(call(&server, "GET", &path, Body::empty()).await.0, 409);
    server
        .broadcast("/events", "UPDATE", json!(7), None)
        .await
        .unwrap();
    let (status, messages) = tokio::time::timeout(Duration::from_secs(1), first)
        .await
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(messages.as_array().unwrap().len(), 1);
    assert_eq!(messages[0]["msg"]["data"], 7);
    server.shutdown();
}

#[tokio::test]
async fn route_registration_rejects_ambiguity_and_allows_methods_on_the_same_pattern() {
    assert!(
        std::panic::catch_unwind(|| Router::new()
            .get("/users/{id}", |_| async { Ok(Value::Null) })
            .post("/users/{name}", |_| async { Ok(Value::Null) }))
        .is_err()
    );
    assert!(
        std::panic::catch_unwind(|| Router::new()
            .get("/same", |_| async { Ok(Value::Null) })
            .get("/same", |_| async { Ok(Value::Null) }))
        .is_err()
    );
    assert!(
        std::panic::catch_unwind(|| Router::new().get("/.neorest", |_| async { Ok(Value::Null) }))
            .is_err()
    );
    let server = Router::new()
        .get("/users/{id}", |r| async move {
            Ok(json!({"read":r.params["id"]}))
        })
        .post("/users/{id}", |r| async move {
            Ok(json!({"write":r.params["id"]}))
        })
        .build();
    assert_eq!(
        call(&server, "GET", "/users/alice", Body::empty()).await.1,
        json!({"read":"alice"})
    );
    assert_eq!(
        call(&server, "POST", "/users/alice", Body::empty()).await.1,
        json!({"write":"alice"})
    );
    assert_eq!(
        call(&server, "GET", "/users/%FF", Body::empty()).await.0,
        400
    );
    server.shutdown();
}

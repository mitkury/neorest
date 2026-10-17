#![cfg(feature = "client")]
use futures_util::StreamExt;
use neorest::{
    Config, Error, Router, Server, Value,
    client::{Client, Options, Transport},
    json,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::time::timeout;

async fn start(router: Router) -> (Server, String, tokio::task::JoinHandle<()>) {
    let server = router.build();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = server
        .axum()
        .route("/host", axum::routing::get(|| async { "host route" }));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (server, url, task)
}
fn routes(config: Config) -> Router {
    Router::new()
        .config(config)
        .get("/items/latest", |_| async { Ok(json!("static wins")) })
        .get("/items/{id}", |r| async move {
            Ok(json!({"id":r.params["id"], "q":r.query.get("q")}))
        })
        .post("/items", |r| async move {
            r.server
                .broadcast("/items", "POST", r.data.clone(), r.connection.as_ref())
                .await?;
            Ok(r.data)
        })
        .delete("/items/{id}", |r| async move {
            Ok(json!({"deleted":r.params["id"]}))
        })
}

#[tokio::test]
async fn native_clients_share_routes_subscriptions_and_host_server() {
    for transport in [Transport::Http, Transport::WebSocket, Transport::Auto] {
        let (server, url, task) = start(routes(Config::default())).await;
        let options = Options {
            transport,
            ..Options::default()
        };
        let mut first = Client::connect(&url, options.clone()).await.unwrap();
        let second = Client::connect(&url, options).await.unwrap();
        assert_eq!(
            first.get("/items/latest").await.unwrap(),
            json!("static wins")
        );
        assert_eq!(
            first.get("/items/hello%20world?q=yes").await.unwrap(),
            json!({"id":"hello world", "q":"yes"})
        );
        assert_eq!(
            first.delete("/items/42").await.unwrap(),
            json!({"deleted":"42"})
        );
        assert_eq!(first.get("/missing").await.unwrap_err().status, 404);
        assert_eq!(first.get("/items").await.unwrap_err().status, 405);
        let mut events = first.events();
        let mut sender_events = second.events();
        first.subscribe("/items").await.unwrap();
        first.subscribe("/items").await.unwrap();
        second
            .post("/items", json!({"text":"hello"}))
            .await
            .unwrap();
        let event = timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.data, json!({"text":"hello"}));
        assert!(events.try_recv().is_err());
        assert!(sender_events.try_recv().is_err());
        first.unsubscribe("/items").await.unwrap();
        assert_eq!(
            server
                .broadcast("/items", "UPDATE", json!(2), None)
                .await
                .unwrap(),
            0
        );
        first.subscribe("/items").await.unwrap();
        first.reconnect().await.unwrap();
        server
            .broadcast("/items", "UPDATE", json!(3), None)
            .await
            .unwrap();
        assert_eq!(
            timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .unwrap()
                .data,
            json!(3)
        );
        let http = reqwest::Client::new();
        assert_eq!(
            http.get(format!("{url}/host"))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "host route"
        );
        assert_eq!(
            http.get(format!("{url}/items/latest"))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap(),
            json!("static wins")
        );
        server.shutdown();
        task.abort();
    }
}

#[tokio::test]
async fn authentication_is_immutable_and_revocation_checks_each_broadcast() {
    let allowed = Arc::new(AtomicBool::new(true));
    let policy = allowed.clone();
    let router = Router::new()
        .authenticate(|headers| async move {
            let id = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| Error::new(401, "Missing token"))?;
            Ok(json!({"id":id}))
        })
        .get("/who", |r| async move { Ok(r.identity.unwrap()) })
        .get("/headers", |r| async move {
            Ok(json!(
                r.headers.get("authorization").and_then(|v| v.to_str().ok())
            ))
        })
        .topic("/users/{id}/events", move |ctx| {
            let allowed = policy.clone();
            async move {
                if allowed.load(Ordering::SeqCst)
                    && ctx.connection.identity().unwrap()["id"] == ctx.params["id"]
                {
                    Ok(())
                } else {
                    Err(Error::forbidden())
                }
            }
        });
    let (server, url, task) = start(router).await;
    assert!(matches!(
        Client::connect(&url, Options::default()).await,
        Err(Error { status: 401, .. })
    ));
    let mut options = Options::default();
    options
        .headers
        .insert("authorization", "alice".parse().unwrap());
    let mut client = Client::connect(&url, options).await.unwrap();
    assert_eq!(client.get("/who").await.unwrap(), json!({"id":"alice"}));
    assert_eq!(client.get("/headers").await.unwrap(), json!("alice"));
    assert_eq!(
        client
            .subscribe("/users/bob/events")
            .await
            .unwrap_err()
            .status,
        403
    );
    client.subscribe("/users/alice/events").await.unwrap();
    let mut events = client.events();
    assert_eq!(
        server
            .broadcast("/users/alice/events", "UPDATE", json!(1), None)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap()
            .data,
        json!(1)
    );
    allowed.store(false, Ordering::SeqCst);
    assert_eq!(
        server
            .broadcast("/users/alice/events", "UPDATE", json!(2), None)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        reqwest::get(format!("{url}/who")).await.unwrap().status(),
        401
    );
    server.shutdown();
    task.abort();
}

async fn bootstrap(url: &str, secret: &str) -> Value {
    reqwest::get(format!("{url}/.neorest?secret={secret}"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}
async fn post(url: &str, secret: &str, client: &Value, value: Value) -> reqwest::Response {
    reqwest::Client::new()
        .post(format!(
            "{url}/.neorest?secret={secret}&clientId={}",
            client["clientId"].as_str().unwrap()
        ))
        .json(&value)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn duplicate_mutations_execute_once_even_when_sent_concurrently() {
    let count = Arc::new(AtomicUsize::new(0));
    let handler_count = count.clone();
    let (server, url, task) = start(Router::new().post("/increment", move |_| {
        let count = handler_count.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            Ok(json!(count.fetch_add(1, Ordering::SeqCst)))
        }
    }))
    .await;
    let secret = "a".repeat(64);
    let client = bootstrap(&url, &secret).await;
    let message = json!({"id":5, "msg":{"type":"route", "verb":"POST", "route":"/increment"}});
    let (a, b) = tokio::join!(
        post(&url, &secret, &client, message.clone()),
        post(&url, &secret, &client, message)
    );
    assert_eq!(
        a.json::<Value>().await.unwrap(),
        b.json::<Value>().await.unwrap()
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let forged = post(
        &url,
        &"b".repeat(64),
        &client,
        json!({"id":6,"msg":{"type":"ping"}}),
    )
    .await;
    assert_eq!(forged.status(), 401);
    let secret_set = post(
        &url,
        &secret,
        &client,
        json!({"id":7,"msg":{"type":"set","key":"identity","value":{"id":"admin"}}}),
    )
    .await
    .json::<Value>()
    .await
    .unwrap();
    assert_eq!(secret_set["msg"]["status"], 403);
    server.shutdown();
    task.abort();
}

#[tokio::test]
async fn upgrade_is_single_use_preserves_subscriptions_and_rejects_stale_http() {
    let (server, url, task) = start(routes(Config::default())).await;
    let secret = "c".repeat(64);
    let client = bootstrap(&url, &secret).await;
    assert_eq!(
        post(
            &url,
            &secret,
            &client,
            json!({"id":1, "msg":{"type":"on", "route":"/items"}})
        )
        .await
        .status(),
        200
    );
    let ws_url = format!(
        "{}/.neorest?secret={secret}&clientId={}&upgradeToken={}",
        url.replacen("http", "ws", 1),
        client["clientId"].as_str().unwrap(),
        client["upgradeToken"].as_str().unwrap()
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    assert!(tokio_tungstenite::connect_async(&ws_url).await.is_err());
    assert_eq!(
        post(
            &url,
            &secret,
            &client,
            json!({"id":2,"msg":{"type":"ping"}})
        )
        .await
        .status(),
        409
    );
    server
        .broadcast("/items", "UPDATE", json!(9), None)
        .await
        .unwrap();
    loop {
        let message = timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if message.is_text() {
            assert_eq!(
                serde_json::from_str::<Value>(message.to_text().unwrap()).unwrap()["msg"]["data"],
                9
            );
            break;
        }
    }
    ws.close(None).await.unwrap();
    drop(ws);
    tokio::time::sleep(Duration::from_millis(30)).await;
    let resumed = bootstrap(&url, &secret).await;
    assert!(resumed["clientId"].is_string(), "{resumed}");
    assert_eq!(
        server
            .broadcast("/items", "UPDATE", json!(10), None)
            .await
            .unwrap(),
        1
    );
    server.shutdown();
    task.abort();
}

#[tokio::test]
async fn limits_origins_timeouts_and_http_fallback() {
    let config = Config {
        websocket: false,
        max_subscriptions: 1,
        max_message_bytes: 512,
        max_messages_per_second: None,
        request_timeout: Duration::from_millis(100),
        ..Config::default()
    };
    let (server, url, task) = start(routes(config).get("/slow", |_| async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        Ok(Value::Null)
    }))
    .await;
    let mut client = Client::connect(&url, Options::default()).await.unwrap();
    assert_eq!(client.transport(), Transport::Http);
    client.subscribe("/one").await.unwrap();
    assert_eq!(client.subscribe("/two").await.unwrap_err().status, 429);
    assert_eq!(client.get("/slow").await.unwrap_err().status, 408);
    let http = reqwest::Client::new();
    assert_eq!(
        http.post(format!("{url}/items"))
            .body("x".repeat(513))
            .send()
            .await
            .unwrap()
            .status(),
        413
    );
    assert_eq!(
        http.get(format!("{url}/.neorest"))
            .header("origin", "https://evil.example")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        http.post(format!("{url}/items"))
            .body("{")
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    server.shutdown();
    task.abort();
}

#[tokio::test]
async fn slow_poll_consumer_closes_and_shutdown_wakes_pending_poll() {
    let config = Config {
        max_queued_messages: 2,
        long_poll_timeout: Duration::from_secs(2),
        ..Config::default()
    };
    let (server, url, task) = start(routes(config)).await;
    let secret = "d".repeat(64);
    let client = bootstrap(&url, &secret).await;
    post(
        &url,
        &secret,
        &client,
        json!({"id":1,"msg":{"type":"on","route":"/items"}}),
    )
    .await;
    assert_eq!(
        server
            .broadcast("/items", "POST", json!(1), None)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        server
            .broadcast("/items", "POST", json!(2), None)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        server
            .broadcast("/items", "POST", json!(3), None)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        post(
            &url,
            &secret,
            &client,
            json!({"id":2,"msg":{"type":"ping"}})
        )
        .await
        .status(),
        401
    );
    let secret = "e".repeat(64);
    let client = bootstrap(&url, &secret).await;
    let poll_url = format!(
        "{url}/.neorest?secret={secret}&clientId={}&poll=true",
        client["clientId"].as_str().unwrap()
    );
    let poll = tokio::spawn(async move { reqwest::get(poll_url).await.unwrap().status() });
    tokio::time::sleep(Duration::from_millis(30)).await;
    server.shutdown();
    assert_eq!(
        timeout(Duration::from_secs(1), poll)
            .await
            .unwrap()
            .unwrap(),
        503
    );
    task.abort();
}

#[tokio::test]
async fn canceled_client_request_does_not_poison_later_requests() {
    let (server, url, task) = start(routes(Config::default()).get("/wait", |_| async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        Ok(json!(true))
    }))
    .await;
    let client = Client::connect(&url, Options::default()).await.unwrap();
    assert!(
        timeout(Duration::from_millis(5), client.get("/wait"))
            .await
            .is_err()
    );
    assert_eq!(
        client.get("/items/latest").await.unwrap(),
        json!("static wins")
    );
    server.shutdown();
    task.abort();
}

#[tokio::test]
async fn custom_status_and_native_http_composition() {
    let (server, url, task) = start(
        Router::new()
            .post("/created", |_| async {
                Ok(neorest::Reply {
                    status: axum::http::StatusCode::CREATED,
                    data: json!({"id":1}),
                })
            })
            .delete("/gone", |_| async {
                Ok(neorest::Reply {
                    status: axum::http::StatusCode::NO_CONTENT,
                    data: Value::Null,
                })
            }),
    )
    .await;
    let http = reqwest::Client::new();
    let response = http.post(format!("{url}/created")).send().await.unwrap();
    assert_eq!(response.status(), 201);
    assert_eq!(response.json::<Value>().await.unwrap(), json!({"id":1}));
    let response = http.delete(format!("{url}/gone")).send().await.unwrap();
    assert_eq!(response.status(), 204);
    assert!(response.bytes().await.unwrap().is_empty());
    let secret = "1".repeat(64);
    let client = bootstrap(&url, &secret).await;
    let response = post(
        &url,
        &secret,
        &client,
        json!({"id":1,"msg":{"type":"route","verb":"POST","route":"/created"}}),
    )
    .await
    .json::<Value>()
    .await
    .unwrap();
    assert_eq!(response["msg"]["status"], 201);
    server.shutdown();
    task.abort();
}

#[tokio::test]
async fn websocket_disconnect_releases_lease_while_handler_is_pending() {
    let started = Arc::new(tokio::sync::Notify::new());
    let notify = started.clone();
    let (server, url, task) = start(Router::new().post("/wait", move |_| {
        let notify = notify.clone();
        async move {
            notify.notify_one();
            std::future::pending::<neorest::Result<Value>>().await
        }
    }))
    .await;
    let secret = "2".repeat(64);
    let ws_url = format!("{}/.neorest?secret={secret}", url.replacen("http", "ws", 1));
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    use futures_util::SinkExt;
    ws.send(tokio_tungstenite::tungstenite::Message::Text(
        json!({"id":1,"msg":{"type":"route","verb":"POST","route":"/wait"}})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    timeout(Duration::from_secs(1), started.notified())
        .await
        .unwrap();
    ws.close(None).await.unwrap();
    drop(ws);
    timeout(Duration::from_secs(1), async {
        loop {
            if let Ok((mut new, _)) = tokio_tungstenite::connect_async(&ws_url).await {
                new.close(None).await.unwrap();
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    server.shutdown();
    task.abort();
}

#[tokio::test]
async fn idle_http_sessions_release_connection_capacity_and_message_limits_apply() {
    let config = Config {
        max_connections: 1,
        max_messages_per_second: Some(1),
        idle_timeout: Duration::from_millis(100),
        long_poll_timeout: Duration::from_millis(20),
        ..Config::default()
    };
    let (server, url, task) = start(Router::new().config(config)).await;
    let secret = "3".repeat(64);
    let client = bootstrap(&url, &secret).await;
    assert_eq!(
        post(
            &url,
            &secret,
            &client,
            json!({"id":1,"msg":{"type":"ping"}})
        )
        .await
        .json::<Value>()
        .await
        .unwrap()["msg"]["status"],
        200
    );
    assert_eq!(
        post(
            &url,
            &secret,
            &client,
            json!({"id":2,"msg":{"type":"ping"}})
        )
        .await
        .json::<Value>()
        .await
        .unwrap()["msg"]["status"],
        429
    );
    assert_eq!(
        reqwest::get(format!("{url}/.neorest"))
            .await
            .unwrap()
            .status(),
        503
    );
    timeout(Duration::from_secs(2), async {
        while server.connection_count() != 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        reqwest::get(format!("{url}/.neorest"))
            .await
            .unwrap()
            .status(),
        200
    );
    server.shutdown();
    task.abort();
}

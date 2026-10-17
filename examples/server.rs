use neorest::{Config, Error, Router, json};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let count = Arc::new(AtomicU64::new(0));
    let config = Config {
        max_messages_per_second: if std::env::var_os("BENCHMARK").is_some() {
            None
        } else {
            Some(100)
        },
        websocket: std::env::var_os("HTTP_ONLY").is_none(),
        ..Config::default()
    };
    let mut router = Router::new().config(config);
    if std::env::var_os("REQUIRE_AUTH").is_some() {
        router = router.authenticate(|headers| async move {
            let user = headers
                .get("x-user")
                .or_else(|| headers.get("cookie"))
                .and_then(|h| h.to_str().ok())
                .ok_or_else(|| Error::new(401, "Login required"))?;
            Ok(json!({"id":user}))
        });
    }
    #[cfg(feature = "webrtc")]
    {
        use neorest::live::{
            LiveRoute,
            webrtc::{
                rtp_transceiver::rtp_codec::RTCRtpCodecCapability,
                track::track_local::{
                    TrackLocalWriter, track_local_static_rtp::TrackLocalStaticRTP,
                },
            },
        };
        router = router.live(
            "/live/{id}",
            LiveRoute::new().open(|ctx| async move {
                ctx.peer.on_data_channel(Box::new(|channel| {
                    Box::pin(async move {
                        let weak = Arc::downgrade(&channel);
                        channel.on_message(Box::new(move |message| {
                            let channel = weak.upgrade();
                            Box::pin(async move {
                                if let Some(channel) = channel {
                                    let _ = channel.send(&message.data).await;
                                }
                            })
                        }));
                    })
                }));
                let output = Arc::new(TrackLocalStaticRTP::new(
                    RTCRtpCodecCapability {
                        mime_type: "audio/opus".into(),
                        clock_rate: 48_000,
                        channels: 2,
                        ..Default::default()
                    },
                    "audio".into(),
                    "echo".into(),
                ));
                ctx.peer
                    .add_track(output.clone())
                    .await
                    .map_err(|_| Error::new(500, "Cannot add audio"))?;
                ctx.peer.on_track(Box::new(move |track, _, _| {
                let output = output.clone(); let closed = ctx.closed.clone();
                Box::pin(async move {
                    tokio::spawn(async move {
                        loop {
                            tokio::select! {
                                _ = closed.cancelled() => break,
                                packet = track.read_rtp() => match packet {
                                    Ok((packet, _)) => { let _ = output.write_rtp(&packet).await; },
                                    Err(_) => break,
                                }
                            }
                        }
                    });
                })
            }));
                Ok(())
            }),
        );
    }
    let server = router
        .live_room("/calls/{id}", neorest::LiveRoom::new())
        .get("/ping", |_| async { Ok(json!("pong")) })
        .post("/echo", |request| async move { Ok(request.data) })
        .get("/users/{id}", |request| async move {
            Ok(json!({"id":request.params["id"], "identity":request.identity}))
        })
        .post("/counter", move |_| {
            let count = count.clone();
            async move { Ok(json!(count.fetch_add(1, Ordering::SeqCst) + 1)) }
        })
        .delete("/messages/{id}", |request| async move {
            Ok(json!({"deleted":request.params["id"]}))
        })
        .post("/messages", |request| async move {
            request
                .server
                .broadcast(
                    "/messages",
                    "POST",
                    request.data.clone(),
                    request.connection.as_ref(),
                )
                .await?;
            Ok(request.data)
        })
        .get("/slow", |_| async {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            Ok(json!("done"))
        })
        .topic("/users/{id}/events", |ctx| async move {
            if ctx.connection.identity().and_then(|v| v["id"].as_str())
                == Some(ctx.params["id"].as_str())
            {
                Ok(())
            } else {
                Err(Error::forbidden())
            }
        })
        .build();
    let port = std::env::var("PORT").unwrap_or_else(|_| "8080".into());
    let listener = tokio::net::TcpListener::bind(format!("127.0.0.1:{port}")).await?;
    println!("{}", listener.local_addr()?);
    let shutdown = server.clone();
    axum::serve(listener, server.axum())
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            shutdown.shutdown();
        })
        .await?;
    Ok(())
}

//! Optional server WebRTC. Neorest owns signaling and lifecycle; applications use the native peer API.
use crate::{Connection, Error, Method, Request, Result, Router, Value, json};
use futures_util::future::BoxFuture;
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;
use webrtc::{
    api::{
        APIBuilder, interceptor_registry::register_default_interceptors, media_engine::MediaEngine,
    },
    interceptor::registry::Registry,
    peer_connection::{
        RTCPeerConnection, configuration::RTCConfiguration,
        peer_connection_state::RTCPeerConnectionState,
        sdp::session_description::RTCSessionDescription,
    },
};

pub use webrtc;

#[derive(Clone)]
pub struct Context {
    pub connection: Connection,
    pub path: String,
    pub params: std::collections::BTreeMap<String, String>,
    pub peer: Arc<RTCPeerConnection>,
    pub session_id: String,
    /// Applications can use this to stop media producers and tool tasks.
    pub closed: CancellationToken,
}

type Open = Arc<dyn Fn(Context) -> BoxFuture<'static, Result<()>> + Send + Sync>;
type Authorize = Arc<dyn Fn(Connection, String) -> BoxFuture<'static, Result<()>> + Send + Sync>;

#[derive(Clone)]
pub struct LiveRoute {
    pub rtc: RTCConfiguration,
    pub max_sessions: usize,
    pub offer_timeout: Duration,
    pub negotiation_timeout: Duration,
    pub disconnected_grace: Duration,
    open: Option<Open>,
    authorize: Option<Authorize>,
    sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
}
impl Default for LiveRoute {
    fn default() -> Self {
        Self {
            rtc: RTCConfiguration::default(),
            max_sessions: 1024,
            offer_timeout: Duration::from_secs(60),
            negotiation_timeout: Duration::from_secs(20),
            disconnected_grace: Duration::from_secs(8),
            open: None,
            authorize: None,
            sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}
impl LiveRoute {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn authorize<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(Connection, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.authorize = Some(Arc::new(move |c, p| Box::pin(f(c, p))));
        self
    }
    pub fn open<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.open = Some(Arc::new(move |ctx| Box::pin(f(ctx))));
        self
    }

    async fn handle(&self, request: Request) -> Result<Value> {
        let connection = request
            .connection
            .as_ref()
            .ok_or_else(|| Error::bad_request("LIVE requires a persistent connection"))?;
        match request.data["action"].as_str() {
            Some("join") => self.join(&request, connection).await,
            Some("leave") => {
                let session = self.owned(&request, connection, false)?;
                self.sessions.lock().unwrap().remove(&request.path);
                session.context.closed.cancel();
                Ok(json!("OK"))
            }
            Some("signal") => {
                let session = self.owned(&request, connection, true)?;
                if request.data["targetParticipantId"] != session.server_id {
                    return Err(Error::new(404, "Unknown participant"));
                }
                let attempt = id(&request.data, "attemptId")?;
                let sequence = request.data["sequence"]
                    .as_u64()
                    .filter(|n| *n < 512)
                    .ok_or_else(|| Error::bad_request("Invalid signal sequence"))?;
                let mut signals = session.signals.lock().await;
                let previous = signals
                    .sequences
                    .iter()
                    .find(|(a, _)| a == attempt)
                    .map(|(_, n)| *n);
                if previous.is_some_and(|n| sequence <= n) {
                    return Ok(json!("OK"));
                }
                if sequence != previous.map_or(0, |n| n + 1) {
                    return Err(Error::new(409, "Signals must be sequential"));
                }
                let signal = &request.data["signal"];
                match signal["type"].as_str() {
                    Some("description") => {
                        if signal["description"]["type"] != "offer" {
                            return Err(Error::new(409, "Client must offer"));
                        }
                        let sdp = signal["description"]["sdp"]
                            .as_str()
                            .filter(|s| !s.is_empty() && s.len() <= 256 * 1024)
                            .ok_or_else(|| Error::bad_request("Invalid SDP"))?;
                        let offer = RTCSessionDescription::offer(sdp.into()).map_err(rtc_error)?;
                        let peer = &session.context.peer;
                        // A complete answer avoids another signaling queue and candidate callback state machine.
                        // Incoming browser trickle ICE is still supported.
                        let answer = async {
                            peer.set_remote_description(offer)
                                .await
                                .map_err(rtc_error)?;
                            let mut gathering = peer.gathering_complete_promise().await;
                            let answer = peer.create_answer(None).await.map_err(rtc_error)?;
                            peer.set_local_description(answer)
                                .await
                                .map_err(rtc_error)?;
                            gathering.recv().await;
                            peer.local_description()
                                .await
                                .ok_or_else(|| Error::new(500, "Missing SDP answer"))
                        };
                        let answer =
                            match tokio::time::timeout(self.negotiation_timeout, answer).await {
                                Ok(Ok(answer)) => answer,
                                _ => {
                                    session.context.closed.cancel();
                                    return Err(Error::new(502, "WebRTC negotiation failed"));
                                }
                            };
                        signals.active = attempt.into();
                        *session.deadline.lock().unwrap() =
                            Some(Instant::now() + self.negotiation_timeout);
                        connection.send(&request.path, "LIVE", json!({"action":"signal", "sessionId":session.context.session_id,
                            "fromParticipantId":session.server_id, "attemptId":attempt, "sequence":0,
                            "signal":{"type":"description", "description":{"type":"answer", "sdp":answer.sdp}}}))?;
                        connection.send(&request.path, "LIVE", json!({"action":"signal", "sessionId":session.context.session_id,
                            "fromParticipantId":session.server_id, "attemptId":attempt, "sequence":1,
                            "signal":{"type":"candidates-complete"}}))?;
                    }
                    Some("candidate") if signals.active == attempt => {
                        if signal["candidate"]["candidate"]
                            .as_str()
                            .is_none_or(|s| s.len() > 16 * 1024)
                        {
                            return Err(Error::bad_request("Invalid ICE candidate"));
                        }
                        let candidate = serde_json::from_value(signal["candidate"].clone())
                            .map_err(|_| Error::bad_request("Invalid ICE candidate"))?;
                        session
                            .context
                            .peer
                            .add_ice_candidate(candidate)
                            .await
                            .map_err(rtc_error)?;
                    }
                    Some("candidates-complete") if signals.active == attempt => {}
                    _ => return Err(Error::new(409, "Invalid signal or inactive attempt")),
                }
                if let Some((_, n)) = signals.sequences.iter_mut().find(|(a, _)| a == attempt) {
                    *n = sequence;
                } else {
                    signals.sequences.push_back((attempt.into(), sequence));
                    if signals.sequences.len() > 16 {
                        signals.sequences.pop_front();
                    }
                }
                Ok(json!("OK"))
            }
            _ => Err(Error::bad_request("Unknown live action")),
        }
    }

    fn owned(
        &self,
        request: &Request,
        connection: &Connection,
        require_id: bool,
    ) -> Result<Arc<Session>> {
        let session = self
            .sessions
            .lock()
            .unwrap()
            .get(&request.path)
            .cloned()
            .ok_or_else(|| Error::new(404, "Live session not found"))?;
        if session.context.connection.id() != connection.id() {
            return Err(Error::forbidden());
        }
        if (require_id || request.data.get("sessionId").is_some())
            && id(&request.data, "sessionId")? != session.context.session_id
        {
            return Err(Error::new(404, "Live session not found"));
        }
        if session.context.closed.is_cancelled() {
            return Err(Error::new(410, "Live session closed"));
        }
        Ok(session)
    }

    async fn join(&self, request: &Request, connection: &Connection) -> Result<Value> {
        if let Some(authorize) = &self.authorize {
            authorize(connection.clone(), request.path.clone()).await?;
        }
        if let Some(session) = self.sessions.lock().unwrap().get(&request.path) {
            if session.context.connection.id() != connection.id() {
                return Err(Error::new(409, "Live route already owned"));
            }
            if session.context.closed.is_cancelled() {
                return Err(Error::new(410, "Live session closed"));
            }
            return Ok(self.join_result(session));
        }
        let mut media = MediaEngine::default();
        media.register_default_codecs().map_err(rtc_error)?;
        let registry =
            register_default_interceptors(Registry::new(), &mut media).map_err(rtc_error)?;
        let api = APIBuilder::new()
            .with_media_engine(media)
            .with_interceptor_registry(registry)
            .build();
        let peer = Arc::new(
            api.new_peer_connection(self.rtc.clone())
                .await
                .map_err(rtc_error)?,
        );
        let mut cleanup = PendingPeer(Some(peer.clone()));
        let session = Arc::new(Session {
            context: Context {
                connection: connection.clone(),
                path: request.path.clone(),
                params: request.params.clone(),
                peer,
                session_id: new_id(),
                closed: CancellationToken::new(),
            },
            participant_id: new_id(),
            server_id: new_id(),
            signals: tokio::sync::Mutex::new(Signals::default()),
            deadline: Mutex::new(Some(Instant::now() + self.offer_timeout)),
        });
        {
            let mut sessions = self.sessions.lock().unwrap();
            if sessions.contains_key(&request.path) {
                return Err(Error::new(409, "Live route already owned"));
            }
            if sessions.len() >= self.max_sessions
                || sessions
                    .values()
                    .filter(|s| s.context.connection.id() == connection.id())
                    .count()
                    >= 16
            {
                return Err(Error::new(429, "Live session limit reached"));
            }
            sessions.insert(request.path.clone(), session.clone());
        }
        // The supervisor owns cleanup even if a caller cancels a join or signaling request.
        let sessions = Arc::downgrade(&self.sessions);
        let watched = session.clone();
        let recovery = self.disconnected_grace + self.negotiation_timeout;
        let shutdown = request.server.0.shutdown.clone();
        tokio::spawn(async move {
            let ctx = &watched.context;
            let mut tick = tokio::time::interval(Duration::from_millis(250));
            let reason = loop {
                tokio::select! {
                    _ = ctx.closed.cancelled() => break "left",
                    _ = ctx.connection.closed() => break "connection-closed",
                    _ = shutdown.cancelled() => break "server-closed",
                    _ = tick.tick() => {
                        let state = ctx.peer.connection_state();
                        let mut deadline = watched.deadline.lock().unwrap();
                        if state == RTCPeerConnectionState::Connected { *deadline = None; }
                        else if matches!(state, RTCPeerConnectionState::Disconnected | RTCPeerConnectionState::Failed) && deadline.is_none() {
                            *deadline = Some(Instant::now() + recovery);
                        } else if state == RTCPeerConnectionState::Closed { break "peer-failed"; }
                        if deadline.is_some_and(|time| Instant::now() >= time) { break "peer-failed"; }
                    }
                }
            };
            ctx.closed.cancel();
            let _ = ctx.connection.send(
                &ctx.path,
                "LIVE",
                json!({"action":"session-closed", "sessionId":ctx.session_id, "reason":reason}),
            );
            if let Some(sessions) = sessions.upgrade() {
                let mut sessions = sessions.lock().unwrap();
                if sessions
                    .get(&ctx.path)
                    .is_some_and(|current| Arc::ptr_eq(current, &watched))
                {
                    sessions.remove(&ctx.path);
                }
            }
            let _ = tokio::time::timeout(Duration::from_secs(5), ctx.peer.close()).await;
        });
        cleanup.0.take();
        let mut opening = CancelOnDrop(Some(session.context.closed.clone()));
        if let Some(open) = &self.open {
            match tokio::time::timeout(
                request.server.config().request_timeout,
                open(session.context.clone()),
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    session.context.closed.cancel();
                    return Err(error);
                }
                Err(_) => {
                    session.context.closed.cancel();
                    return Err(Error::new(408, "Live open timed out"));
                }
            }
        }
        opening.0.take();
        Ok(self.join_result(&session))
    }

    fn join_result(&self, session: &Session) -> Value {
        let ice: Vec<_> = self
            .rtc
            .ice_servers
            .iter()
            .map(|s| json!({"urls":s.urls, "username":s.username, "credential":s.credential}))
            .collect();
        json!({"protocol":1, "sessionId":session.context.session_id, "participantId":session.participant_id,
            "path":session.context.path, "iceServers":ice, "peers":[{"participantId":session.server_id, "offerer":true}]})
    }
}

impl Router {
    pub fn live(self, path: &str, live: LiveRoute) -> Self {
        assert!(
            live.max_sessions > 0
                && !live.offer_timeout.is_zero()
                && !live.negotiation_timeout.is_zero()
        );
        self.route(Method::Live, path, move |request| {
            let live = live.clone();
            async move { live.handle(request).await }
        })
    }
}

struct Session {
    context: Context,
    participant_id: String,
    server_id: String,
    signals: tokio::sync::Mutex<Signals>,
    deadline: Mutex<Option<Instant>>,
}
#[derive(Default)]
struct Signals {
    active: String,
    sequences: VecDeque<(String, u64)>,
}
struct PendingPeer(Option<Arc<RTCPeerConnection>>);
impl Drop for PendingPeer {
    fn drop(&mut self) {
        if let Some(peer) = self.0.take() {
            tokio::spawn(async move {
                let _ = peer.close().await;
            });
        }
    }
}
fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}
fn id<'a>(data: &'a Value, key: &str) -> Result<&'a str> {
    data[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .ok_or_else(|| Error::bad_request(format!("Invalid {key}")))
}
fn rtc_error(error: impl std::fmt::Display) -> Error {
    Error::new(502, format!("WebRTC: {error}"))
}

struct CancelOnDrop(Option<CancellationToken>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(token) = &self.0 {
            token.cancel();
        }
    }
}

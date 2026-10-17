use crate::session::{Session, Transport};
use crate::{Connection, Envelope, Error, HeaderMap, Message, Method, Reply, Result, Value, json};
use futures_util::{FutureExt, future::BoxFuture};
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

type Handler = Arc<dyn Fn(Request) -> BoxFuture<'static, Result<Reply>> + Send + Sync>;
type Auth = Arc<dyn Fn(HeaderMap) -> BoxFuture<'static, Result<Value>> + Send + Sync>;
type Policy = Arc<dyn Fn(AccessContext) -> BoxFuture<'static, Result<()>> + Send + Sync>;

#[derive(Clone, Debug)]
pub struct Config {
    pub max_connections: usize,
    pub max_message_bytes: usize,
    pub max_queued_messages: usize,
    pub max_queued_bytes: usize,
    pub max_subscriptions: usize,
    pub max_pending_requests: usize,
    pub max_messages_per_second: Option<usize>,
    pub request_timeout: Duration,
    pub long_poll_timeout: Duration,
    pub idle_timeout: Duration,
    pub reconnect_grace: Duration,
    pub plain_http: bool,
    pub websocket: bool,
    /// Explicit browser origins, e.g. https://app.example.com. Missing Origin is allowed for native clients.
    /// Empty means same-origin only. Never trusts forwarded headers.
    pub allowed_origins: Vec<String>,
    pub webtransport_url: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_connections: 10_000,
            max_message_bytes: 1024 * 1024,
            max_queued_messages: 256,
            max_queued_bytes: 4 * 1024 * 1024,
            max_subscriptions: 128,
            max_pending_requests: 32,
            max_messages_per_second: Some(100),
            request_timeout: Duration::from_secs(30),
            long_poll_timeout: Duration::from_secs(25),
            idle_timeout: Duration::from_secs(60),
            reconnect_grace: Duration::from_secs(15),
            plain_http: true,
            websocket: true,
            allowed_origins: Vec::new(),
            webtransport_url: None,
        }
    }
}

pub struct Request {
    pub method: Method,
    pub path: String,
    pub params: BTreeMap<String, String>,
    pub query: BTreeMap<String, String>,
    pub data: Value,
    /// Caller-supplied message or HTTP headers; these do not establish identity.
    pub headers: HeaderMap,
    pub identity: Option<Value>,
    /// Plain HTTP requests have no persistent connection.
    pub connection: Option<Connection>,
    pub server: Server,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Access {
    Subscribe,
    Broadcast,
}

pub struct AccessContext {
    pub access: Access,
    pub path: String,
    pub params: BTreeMap<String, String>,
    pub connection: Connection,
}

/// Build once, then share the immutable route table. No transport traits or adapters.
#[derive(Default)]
pub struct Router {
    config: Config,
    routes: matchit::Router<HashMap<Method, Handler>>,
    policies: matchit::Router<Policy>,
    auth: Option<Auth>,
}

impl Router {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn config(mut self, config: Config) -> Self {
        self.config = config;
        self
    }
    pub fn authenticate<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(HeaderMap) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value>> + Send + 'static,
    {
        self.auth = Some(Arc::new(move |headers| Box::pin(f(headers))));
        self
    }
    /// Patterns use /users/{id} and /files/{*path}. Invalid or conflicting patterns fail at startup.
    pub fn route<F, Fut, T>(mut self, method: Method, path: &str, f: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
        T: Into<Reply> + 'static,
    {
        assert!(
            path.starts_with('/') && !path.starts_with("/.neorest"),
            "Invalid or reserved route"
        );
        let handler: Handler = Arc::new(move |request| {
            let future = f(request);
            Box::pin(async move { future.await.map(Into::into) })
        });
        // matchit does not expose exact-pattern lookup; remove/reinsert preserves conflict detection.
        let mut methods = self.routes.remove(path).unwrap_or_default();
        assert!(
            methods.insert(method, handler).is_none(),
            "Duplicate method on {path}"
        );
        self.routes
            .insert(path, methods)
            .expect("Invalid or conflicting route pattern");
        self
    }
    pub fn get<F, Fut, T>(self, path: &str, f: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
        T: Into<Reply> + 'static,
    {
        self.route(Method::Get, path, f)
    }
    pub fn post<F, Fut, T>(self, path: &str, f: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
        T: Into<Reply> + 'static,
    {
        self.route(Method::Post, path, f)
    }
    pub fn delete<F, Fut, T>(self, path: &str, f: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
        T: Into<Reply> + 'static,
    {
        self.route(Method::Delete, path, f)
    }
    /// One policy checks both registration and each delivery, so revoked access takes effect.
    /// Routes without a matching policy are public; authentication alone does not authorize topics.
    pub fn topic<F, Fut>(mut self, path: &str, f: F) -> Self
    where
        F: Fn(AccessContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.policies
            .insert(path, Arc::new(move |ctx| Box::pin(f(ctx))))
            .expect("Invalid or duplicate topic");
        self
    }
    /// Call inside a Tokio runtime. One maintenance task expires all idle sessions.
    pub fn build(self) -> Server {
        let c = &self.config;
        assert!(
            c.max_connections > 0
                && c.max_message_bytes >= 128
                && c.max_queued_messages > 0
                && c.max_queued_bytes >= c.max_message_bytes
                && c.max_subscriptions > 0
                && c.max_pending_requests > 0
        );
        assert!(
            !c.request_timeout.is_zero()
                && !c.long_poll_timeout.is_zero()
                && c.idle_timeout > c.long_poll_timeout
                && !c.reconnect_grace.is_zero()
        );
        assert!(c.max_messages_per_second != Some(0));
        let server = Server(Arc::new(Inner {
            config: Arc::new(self.config),
            routes: self.routes,
            policies: self.policies,
            auth: self.auth,
            hub: Mutex::new(Hub::default()),
            shutdown: CancellationToken::new(),
        }));
        let weak = Arc::downgrade(&server.0);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            loop {
                interval.tick().await;
                let Some(inner) = weak.upgrade() else { break };
                if inner.shutdown.is_cancelled() {
                    break;
                }
                Server(inner).prune();
            }
        });
        server
    }
}

#[derive(Clone)]
pub struct Server(pub(crate) Arc<Inner>);
pub(crate) struct Inner {
    pub config: Arc<Config>,
    routes: matchit::Router<HashMap<Method, Handler>>,
    policies: matchit::Router<Policy>,
    auth: Option<Auth>,
    hub: Mutex<Hub>,
    pub shutdown: CancellationToken,
}
impl Drop for Inner {
    fn drop(&mut self) {
        self.shutdown.cancel();
        for connection in self.hub.get_mut().unwrap().sessions.values() {
            connection.close();
        }
    }
}

#[derive(Default)]
struct Hub {
    sessions: HashMap<String, Connection>,
    topics: HashMap<String, HashMap<String, Weak<Session>>>,
}

impl Server {
    pub fn config(&self) -> &Config {
        &self.0.config
    }
    pub fn connection_count(&self) -> usize {
        self.0.hub.lock().unwrap().sessions.len()
    }
    pub fn shutdown(&self) {
        self.0.shutdown.cancel();
        let mut hub = self.0.hub.lock().unwrap();
        for connection in hub.sessions.values() {
            connection.close();
        }
        *hub = Hub::default();
    }

    pub(crate) async fn authenticate(&self, headers: HeaderMap) -> Result<Option<Value>> {
        match &self.0.auth {
            Some(auth) => self
                .run_callback(async { auth(headers).await }, "Authentication timed out")
                .await
                .map(Some),
            None => Ok(None),
        }
    }

    pub(crate) fn attach(
        &self,
        secret: String,
        identity: Option<Value>,
        transport: Transport,
    ) -> Result<(Connection, u64)> {
        let mut hub = self.0.hub.lock().unwrap();
        if self.0.shutdown.is_cancelled() {
            return Err(Error::unavailable());
        }
        let existing = hub
            .sessions
            .get(&secret)
            .filter(|c| !c.is_closed())
            .cloned();
        let connection = match existing {
            Some(connection) => {
                if connection.identity() != identity.as_ref() {
                    return Err(Error::forbidden());
                }
                let state = connection.0.state.lock().unwrap();
                let expired_http = matches!(state.transport, Transport::Http { .. })
                    && state.last_seen.elapsed() > self.config().idle_timeout;
                if state.transport != Transport::Detached && !expired_http {
                    return Err(Error::new(409, "Connection already active"));
                }
                drop(state);
                connection
            }
            None => {
                if hub.sessions.len() >= self.config().max_connections {
                    return Err(Error::new(503, "Connection limit reached"));
                }
                let connection = Connection::new(secret.clone(), identity, self.0.config.clone());
                hub.sessions.insert(secret, connection.clone());
                connection
            }
        };
        let mut state = connection.0.state.lock().unwrap();
        state.generation += 1;
        state.last_seen = Instant::now();
        state.transport = transport;
        state.replies.clear();
        state.reply_bytes = 0;
        let generation = state.generation;
        drop(state);
        Ok((connection, generation))
    }

    pub(crate) fn bootstrap(&self, secret: String, identity: Option<Value>) -> Result<Value> {
        let client_id = uuid::Uuid::new_v4().to_string();
        let token = uuid::Uuid::new_v4().to_string();
        let (connection, _) = self.attach(
            secret,
            identity,
            Transport::Http {
                client_id: client_id.clone(),
                upgrade_token: token.clone(),
                expires: Instant::now() + Duration::from_secs(30),
            },
        )?;
        Ok(
            json!({"clientId":client_id, "upgradeToken":token, "secret":connection.0.secret,
            "webTransportUrl":self.config().webtransport_url}),
        )
    }

    pub(crate) fn upgrade(
        &self,
        secret: &str,
        client_id: &str,
        token: &str,
    ) -> Result<(Connection, u64)> {
        let hub = self.0.hub.lock().unwrap();
        let connection = hub
            .sessions
            .get(secret)
            .cloned()
            .ok_or_else(|| Error::new(401, "Invalid upgrade ticket"))?;
        let mut state = connection.0.state.lock().unwrap();
        let valid = matches!(&state.transport,
            Transport::Http { client_id: current, upgrade_token, expires }
                if current == client_id && upgrade_token == token && *expires > Instant::now());
        if connection.is_closed() || !valid {
            return Err(Error::new(401, "Invalid upgrade ticket"));
        }
        if connection.0.admission.available_permits() != self.config().max_pending_requests {
            return Err(Error::new(
                409,
                "Wait for pending requests before upgrading",
            ));
        }
        state.transport = Transport::Socket;
        state.generation += 1;
        let generation = state.generation;
        drop(state);
        connection.0.ready.notify_waiters();
        Ok((connection, generation))
    }

    pub(crate) fn http_connection(
        &self,
        client_id: &str,
        secret: &str,
    ) -> Result<(Connection, u64)> {
        let hub = self.0.hub.lock().unwrap();
        let connection = hub
            .sessions
            .get(secret)
            .cloned()
            .filter(|connection| !connection.is_closed())
            .ok_or_else(|| Error::new(401, "Invalid connection"))?;
        let mut state = connection.0.state.lock().unwrap();
        match &state.transport {
            Transport::Http {
                client_id: current, ..
            } if current == client_id => {}
            Transport::Http { .. } => return Err(Error::new(401, "Unknown client")),
            _ => return Err(Error::new(409, "Transport replaced")),
        }
        state.last_seen = Instant::now();
        let generation = state.generation;
        drop(state);
        Ok((connection, generation))
    }

    pub(crate) async fn dispatch(
        &self,
        method: Method,
        route: String,
        data: Value,
        headers: HeaderMap,
        identity: Option<Value>,
        connection: Option<Connection>,
    ) -> Result<Reply> {
        let (path, query) = route.split_once('?').unwrap_or((&route, ""));
        validate_path(path)?;
        let found = self
            .0
            .routes
            .at(path)
            .map_err(|_| Error::new(404, "Route not found"))?;
        let handler = found
            .value
            .get(&method)
            .ok_or_else(|| Error::new(405, "Method not allowed"))?;
        let request = Request {
            method,
            path: path.into(),
            params: decode_params(found.params)?,
            query: url::form_urlencoded::parse(query.as_bytes())
                .into_owned()
                .collect(),
            data,
            headers,
            identity,
            connection,
            server: self.clone(),
        };
        self.run_callback(async { handler(request).await }, "Handler timed out")
            .await
    }

    async fn authorize(&self, connection: &Connection, path: &str, access: Access) -> Result<()> {
        if let Ok(found) = self.0.policies.at(path) {
            let ctx = AccessContext {
                access,
                path: path.into(),
                params: decode_params(found.params)?,
                connection: connection.clone(),
            };
            self.run_callback(
                async { (found.value)(ctx).await },
                "Authorization timed out",
            )
            .await?;
        }
        Ok(())
    }

    /// Delivery is ordered per caller. Returns the number of recipients queued successfully.
    /// Slow consumers are disconnected; callers can refetch durable snapshots after reconnecting.
    pub async fn broadcast(
        &self,
        path: &str,
        action: &str,
        data: Value,
        except: Option<&Connection>,
    ) -> Result<usize> {
        validate_path(path)?;
        let text: Arc<str> = serde_json::to_string(&Envelope::event(path, action, data))
            .unwrap()
            .into();
        if text.len() > self.config().max_message_bytes {
            return Err(Error::new(413, "Outbound message too large"));
        }
        let targets: Vec<_> = self
            .0
            .hub
            .lock()
            .unwrap()
            .topics
            .get(path)
            .map(|topic| {
                topic
                    .values()
                    .filter_map(Weak::upgrade)
                    .map(Connection)
                    .collect()
            })
            .unwrap_or_default();
        let mut sent = 0;
        for connection in targets {
            if except.is_some_and(|other| other.id() == connection.id()) {
                continue;
            }
            if self
                .authorize(&connection, path, Access::Broadcast)
                .await
                .is_err()
            {
                continue;
            }
            if !connection
                .0
                .state
                .lock()
                .unwrap()
                .subscriptions
                .contains(path)
            {
                continue;
            }
            if connection.enqueue(text.clone()).is_ok() {
                sent += 1;
            }
        }
        Ok(sent)
    }

    pub(crate) async fn process(
        &self,
        connection: &Connection,
        generation: u64,
        envelope: Envelope,
    ) -> Result<Option<Arc<str>>> {
        if envelope.id < -1 || envelope.id > 9_007_199_254_740_991 {
            return Err(Error::bad_request("Invalid message ID"));
        }
        let _permit = connection
            .0
            .admission
            .try_acquire()
            .map_err(|_| Error::new(429, "Too many pending requests"))?;
        let _serial = connection.0.incoming.lock().await;
        if !connection.current(generation) {
            return Err(Error::unavailable());
        }
        {
            let mut state = connection.0.state.lock().unwrap();
            state.last_seen = Instant::now();
            if state.rate_started.elapsed() >= Duration::from_secs(1) {
                state.rate_started = Instant::now();
                state.rate_count = 0;
            }
            if self
                .config()
                .max_messages_per_second
                .is_some_and(|limit| state.rate_count >= limit)
            {
                return Ok(Some(
                    serde_json::to_string(&Envelope::response(
                        envelope.id,
                        Err(Error::new(429, "Message rate exceeded")),
                    ))
                    .unwrap()
                    .into(),
                ));
            }
            state.rate_count += 1;
            if envelope.id >= 0
                && let Some((_, reply)) = state.replies.iter().find(|(id, _)| *id == envelope.id)
            {
                return Ok(Some(reply.clone()));
            }
        }
        let result = self.handle(connection, envelope.msg).await;
        if envelope.id == -1 {
            return Ok(None);
        }
        let mut text: Arc<str> = serde_json::to_string(&Envelope::response(envelope.id, result))
            .unwrap()
            .into();
        if text.len() > self.config().max_message_bytes {
            text = serde_json::to_string(&Envelope::response(
                envelope.id,
                Err(Error::new(413, "Response too large")),
            ))
            .unwrap()
            .into();
        }
        let mut state = connection.0.state.lock().unwrap();
        if state.generation == generation {
            state.reply_bytes += text.len();
            state.replies.push_back((envelope.id, text.clone()));
            while state.replies.len() > 256 || state.reply_bytes > self.config().max_queued_bytes {
                let (_, old) = state.replies.pop_front().unwrap();
                state.reply_bytes -= old.len();
            }
        }
        Ok(Some(text))
    }

    async fn handle(&self, connection: &Connection, message: Message) -> Result<Reply> {
        match message {
            Message::Ping => Ok(json!("pong").into()),
            Message::Route {
                verb,
                route,
                data,
                headers,
            } => {
                let method = serde_json::from_value(json!(verb))
                    .map_err(|_| Error::new(405, "Unsupported method"))?;
                let mut parsed = HeaderMap::new();
                for (key, value) in headers {
                    parsed.insert(
                        key.parse::<axum::http::HeaderName>()
                            .map_err(|_| Error::bad_request("Invalid header"))?,
                        value
                            .parse()
                            .map_err(|_| Error::bad_request("Invalid header"))?,
                    );
                }
                self.dispatch(
                    method,
                    route,
                    data,
                    parsed,
                    connection.identity().cloned(),
                    Some(connection.clone()),
                )
                .await
            }
            Message::Subscribe { route } => {
                validate_path(&route)?;
                self.authorize(connection, &route, Access::Subscribe)
                    .await?;
                let mut hub = self.0.hub.lock().unwrap();
                let mut state = connection.0.state.lock().unwrap();
                if connection.is_closed() {
                    return Err(Error::unavailable());
                }
                if !state.subscriptions.contains(&route)
                    && state.subscriptions.len() >= self.config().max_subscriptions
                {
                    return Err(Error::new(429, "Subscription limit reached"));
                }
                state.subscriptions.insert(route.clone());
                hub.topics
                    .entry(route)
                    .or_default()
                    .insert(connection.id().into(), Arc::downgrade(&connection.0));
                Ok(json!("OK").into())
            }
            Message::Unsubscribe { route } => {
                let mut hub = self.0.hub.lock().unwrap();
                connection
                    .0
                    .state
                    .lock()
                    .unwrap()
                    .subscriptions
                    .remove(&route);
                if let Some(topic) = hub.topics.get_mut(&route) {
                    topic.remove(connection.id());
                    if topic.is_empty() {
                        hub.topics.remove(&route);
                    }
                }
                Ok(json!("OK").into())
            }
            Message::Set { key, value } => {
                if ["secret", "identity"].contains(&key.as_str()) {
                    return Err(Error::forbidden());
                }
                let mut state = connection.0.state.lock().unwrap();
                if key.len() > 256
                    || (!state.metadata.contains_key(&key) && state.metadata.len() >= 64)
                {
                    return Err(Error::new(429, "Metadata limit reached"));
                }
                let old = state.metadata.insert(key.clone(), value.clone());
                if serde_json::to_vec(&state.metadata).unwrap().len()
                    > self.config().max_message_bytes
                {
                    if let Some(old) = old {
                        state.metadata.insert(key, old);
                    } else {
                        state.metadata.remove(&key);
                    }
                    return Err(Error::new(413, "Metadata too large"));
                }
                Ok(json!([key, value]).into())
            }
            Message::Response { .. } => Err(Error::bad_request("Unexpected response")),
        }
    }

    fn prune(&self) {
        let mut hub = self.0.hub.lock().unwrap();
        hub.sessions.retain(|_, connection| {
            let state = connection.0.state.lock().unwrap();
            let expired = match state.transport {
                Transport::Detached => state.last_seen.elapsed() > self.config().reconnect_grace,
                Transport::Http { .. } => state.last_seen.elapsed() > self.config().idle_timeout,
                Transport::Socket => false,
            };
            if expired {
                connection.close();
            }
            !connection.is_closed()
        });
        hub.topics.retain(|_, topic| {
            topic.retain(|_, c| c.upgrade().is_some_and(|s| !s.closed.is_cancelled()));
            !topic.is_empty()
        });
    }
}

impl Server {
    // The async block at each call site also catches a panic before a callback returns its future.
    async fn run_callback<T>(
        &self,
        future: impl Future<Output = Result<T>>,
        timeout_message: &str,
    ) -> Result<T> {
        tokio::select! {
            _ = self.0.shutdown.cancelled() => Err(Error::unavailable()),
            result = tokio::time::timeout(self.config().request_timeout, AssertUnwindSafe(future).catch_unwind()) => {
                result.map_err(|_| Error::new(408, timeout_message))?
                    .map_err(|_| Error::new(500, "Internal server error"))?
            }
        }
    }
}

pub(crate) fn validate_path(path: &str) -> Result<()> {
    if !path.starts_with('/') || path.len() > 4096 || path.contains(['?', '#', '{', '}', '*', ':'])
    {
        return Err(Error::bad_request(
            "Expected a concrete absolute route path",
        ));
    }
    Ok(())
}
fn decode_params(params: matchit::Params<'_, '_>) -> Result<BTreeMap<String, String>> {
    params
        .iter()
        .map(|(key, value)| {
            let decoded = percent_encoding::percent_decode_str(value)
                .decode_utf8()
                .map_err(|_| Error::bad_request("Invalid UTF-8 route parameter"))?;
            Ok((key.into(), decoded.into_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reconnect_replaces_credentials_without_duplicating_sessions() {
        let server = Router::new().build();
        let secret = "a".repeat(64);
        let identity = Some(json!({"id":"alice"}));
        let mut previous: Option<Value> = None;
        for _ in 0..64 {
            let bootstrap = server.bootstrap(secret.clone(), identity.clone()).unwrap();
            let client_id = bootstrap["clientId"].as_str().unwrap();
            let (connection, generation) = server.http_connection(client_id, &secret).unwrap();
            assert_eq!(connection.identity(), identity.as_ref());
            assert_eq!(server.connection_count(), 1);
            if let Some(old) = previous {
                assert!(
                    server
                        .http_connection(old["clientId"].as_str().unwrap(), &secret)
                        .is_err()
                );
                assert_eq!(
                    server
                        .upgrade(
                            &secret,
                            old["clientId"].as_str().unwrap(),
                            old["upgradeToken"].as_str().unwrap()
                        )
                        .err()
                        .unwrap()
                        .status,
                    401
                );
            }
            connection.detach(generation);
            assert_eq!(
                server
                    .bootstrap(secret.clone(), Some(json!({"id":"bob"})))
                    .unwrap_err()
                    .status,
                403
            );
            previous = Some(bootstrap);
        }
        server.shutdown();
    }

    #[tokio::test]
    async fn upgrade_credentials_are_bound_expire_and_survive_a_busy_connection() {
        let server = Router::new().build();
        let secret = "b".repeat(64);
        let bootstrap = server.bootstrap(secret.clone(), None).unwrap();
        let client = bootstrap["clientId"].as_str().unwrap();
        let token = bootstrap["upgradeToken"].as_str().unwrap();
        let (connection, _) = server.http_connection(client, &secret).unwrap();
        for (secret, client, token) in [
            ("wrong", client, token),
            (&secret, "wrong", token),
            (&secret, client, "wrong"),
        ] {
            assert_eq!(
                server.upgrade(secret, client, token).err().unwrap().status,
                401
            );
        }
        let permit = connection.0.admission.try_acquire().unwrap();
        assert_eq!(
            server.upgrade(&secret, client, token).err().unwrap().status,
            409
        );
        drop(permit);
        let (_, generation) = server.upgrade(&secret, client, token).unwrap();
        assert_eq!(
            server.upgrade(&secret, client, token).err().unwrap().status,
            401
        );
        connection.detach(generation);
        let bootstrap = server.bootstrap(secret.clone(), None).unwrap();
        if let Transport::Http { expires, .. } = &mut connection.0.state.lock().unwrap().transport {
            *expires = Instant::now() - Duration::from_secs(1);
        }
        assert_eq!(
            server
                .upgrade(
                    &secret,
                    bootstrap["clientId"].as_str().unwrap(),
                    bootstrap["upgradeToken"].as_str().unwrap()
                )
                .err()
                .unwrap()
                .status,
            401
        );
        server.shutdown();
    }
}

use crate::{Config, Envelope, Error, Result, Value};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::sync::{Mutex as AsyncMutex, Notify, Semaphore};
use tokio_util::sync::CancellationToken;

/// A logical connection survives transport replacement. Identity cannot be changed by messages.
#[derive(Clone)]
pub struct Connection(pub(crate) Arc<Session>);

pub(crate) struct Session {
    pub id: String,
    pub secret: String,
    pub identity: Option<Value>,
    pub state: Mutex<State>,
    pub incoming: AsyncMutex<()>,
    pub admission: Semaphore,
    pub poll: AsyncMutex<()>,
    pub ready: Notify,
    pub closed: CancellationToken,
    pub config: Arc<Config>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Transport {
    Http {
        client_id: String,
        upgrade_token: String,
        expires: Instant,
    },
    Socket,
    Detached,
}

pub(crate) struct State {
    pub transport: Transport,
    pub generation: u64,
    pub last_seen: Instant,
    pub subscriptions: HashSet<String>,
    pub metadata: BTreeMap<String, Value>,
    pub queue: VecDeque<Arc<str>>,
    pub queue_bytes: usize,
    pub replies: VecDeque<(i64, Arc<str>)>,
    pub reply_bytes: usize,
    pub rate_started: Instant,
    pub rate_count: usize,
}

impl Connection {
    pub(crate) fn new(secret: String, identity: Option<Value>, config: Arc<Config>) -> Self {
        let now = Instant::now();
        Self(Arc::new(Session {
            id: uuid::Uuid::new_v4().to_string(),
            secret,
            identity,
            state: Mutex::new(State {
                transport: Transport::Detached,
                generation: 0,
                last_seen: now,
                subscriptions: HashSet::new(),
                metadata: BTreeMap::new(),
                queue: VecDeque::new(),
                queue_bytes: 0,
                replies: VecDeque::new(),
                reply_bytes: 0,
                rate_started: now,
                rate_count: 0,
            }),
            incoming: AsyncMutex::new(()),
            admission: Semaphore::new(config.max_pending_requests),
            poll: AsyncMutex::new(()),
            ready: Notify::new(),
            closed: CancellationToken::new(),
            config,
        }))
    }

    pub fn id(&self) -> &str {
        &self.0.id
    }
    pub fn identity(&self) -> Option<&Value> {
        self.0.identity.as_ref()
    }
    /// Client-supplied metadata is untrusted and separate from identity.
    pub fn metadata(&self) -> BTreeMap<String, Value> {
        self.0.state.lock().unwrap().metadata.clone()
    }
    pub fn is_closed(&self) -> bool {
        self.0.closed.is_cancelled()
    }
    pub fn close(&self) {
        self.0.closed.cancel();
    }
    pub async fn closed(&self) {
        self.0.closed.cancelled().await;
    }

    /// Send a targeted event, including during the reconnect grace period.
    pub fn send(&self, route: &str, action: &str, data: Value) -> Result<()> {
        self.enqueue(
            serde_json::to_string(&Envelope::event(route, action, data))
                .unwrap()
                .into(),
        )
    }

    pub(crate) fn enqueue(&self, text: Arc<str>) -> Result<()> {
        let mut state = self.0.state.lock().unwrap();
        if self.is_closed() {
            return Err(Error::unavailable());
        }
        if text.len() > self.0.config.max_message_bytes {
            return Err(Error::new(413, "Outbound message too large"));
        }
        if state.queue.len() >= self.0.config.max_queued_messages
            || state.queue_bytes + text.len() > self.0.config.max_queued_bytes
        {
            self.close();
            return Err(Error::new(
                429,
                "Slow consumer: reconnect and refetch snapshots",
            ));
        }
        state.queue_bytes += text.len();
        state.queue.push_back(text);
        self.0.ready.notify_one();
        Ok(())
    }

    pub(crate) fn take(&self, generation: u64) -> Option<Arc<str>> {
        let mut state = self.0.state.lock().unwrap();
        if state.generation != generation {
            return None;
        }
        let text = state.queue.pop_front()?;
        state.queue_bytes -= text.len();
        Some(text)
    }

    pub(crate) fn current(&self, generation: u64) -> bool {
        !self.is_closed() && self.0.state.lock().unwrap().generation == generation
    }

    pub(crate) fn detach(&self, generation: u64) {
        let mut state = self.0.state.lock().unwrap();
        if state.generation == generation {
            state.transport = Transport::Detached;
            state.last_seen = Instant::now();
        }
    }
}

/// Transport tasks may be cancelled at any await point; this still releases ownership.
pub(crate) struct Lease(pub Connection, pub u64);
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.detach(self.1);
    }
}

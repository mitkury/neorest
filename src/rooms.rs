//! Two-party WebRTC signaling. Media travels between the peers, never through JSON.
use crate::{Connection, Error, Method, Request, Result, Router, Value, json};
use futures_util::future::BoxFuture;
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

type Authorize = Arc<dyn Fn(Connection, String) -> BoxFuture<'static, Result<()>> + Send + Sync>;

#[derive(Clone)]
pub struct LiveRoom {
    pub ice_servers: Vec<Value>,
    pub max_rooms: usize,
    authorize: Option<Authorize>,
    rooms: Arc<Mutex<HashMap<String, Room>>>,
}
impl Default for LiveRoom {
    fn default() -> Self {
        Self {
            ice_servers: Vec::new(),
            max_rooms: 1024,
            authorize: None,
            rooms: Arc::default(),
        }
    }
}
impl LiveRoom {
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
    async fn handle(&self, request: Request) -> Result<Value> {
        let connection = request
            .connection
            .ok_or_else(|| Error::bad_request("LIVE requires a persistent connection"))?;
        if request.data["action"] == "join" {
            if let Some(authorize) = &self.authorize {
                authorize(connection.clone(), request.path.clone()).await?;
            }
            let mut rooms = self.rooms.lock().unwrap();
            if !rooms.contains_key(&request.path) && rooms.len() >= self.max_rooms {
                return Err(Error::new(429, "Room limit reached"));
            }
            let room = rooms.entry(request.path.clone()).or_insert_with(|| Room {
                id: new_id(),
                participants: Vec::new(),
            });
            let index = if let Some(index) = room
                .participants
                .iter()
                .position(|p| p.connection.id() == connection.id())
            {
                index
            } else {
                if room.participants.len() >= 2 {
                    return Err(Error::new(409, "Room is full"));
                }
                let participant = Participant {
                    id: new_id(),
                    connection: connection.clone(),
                    stop: CancellationToken::new(),
                    sequences: VecDeque::new(),
                };
                for peer in &room.participants {
                    peer.connection.send(
                        &request.path,
                        "LIVE",
                        json!({"action":"peer-joined", "sessionId":room.id,
                        "peer":{"participantId":participant.id,"offerer":false}}),
                    )?;
                }
                let stop = participant.stop.clone();
                let member_id = participant.id.clone();
                let weak = Arc::downgrade(&self.rooms);
                let path = request.path.clone();
                let shutdown = request.server.0.shutdown.clone();
                tokio::spawn(async move {
                    tokio::select! {
                        _ = stop.cancelled() => return,
                        _ = connection.closed() => {},
                        _ = shutdown.cancelled() => {},
                    }
                    if let Some(rooms) = weak.upgrade() {
                        remove(
                            &mut rooms.lock().unwrap(),
                            &path,
                            &member_id,
                            "connection-closed",
                        );
                    }
                });
                room.participants.push(participant);
                room.participants.len() - 1
            };
            let participant = &room.participants[index];
            let peers: Vec<_> = room
                .participants
                .iter()
                .filter(|p| p.id != participant.id)
                .map(|p| json!({"participantId":p.id, "offerer":index == 1}))
                .collect();
            return Ok(
                json!({"protocol":1,"sessionId":room.id,"participantId":participant.id,"path":request.path,
                "iceServers":self.ice_servers,"peers":peers}),
            );
        }
        let mut rooms = self.rooms.lock().unwrap();
        let room = rooms
            .get_mut(&request.path)
            .ok_or_else(|| Error::new(404, "Room not found"))?;
        if request.data.get("sessionId").is_some() && request.data["sessionId"] != room.id {
            return Err(Error::new(404, "Room not found"));
        }
        let index = room
            .participants
            .iter()
            .position(|p| p.connection.id() == connection.id())
            .ok_or_else(Error::forbidden)?;
        if request.data["action"] == "leave" {
            let member_id = room.participants[index].id.clone();
            remove(&mut rooms, &request.path, &member_id, "left");
            return Ok(json!("OK"));
        }
        if request.data["action"] != "signal" || request.data["sessionId"] != room.id {
            return Err(Error::bad_request("Invalid room signal"));
        }
        let attempt = request.data["attemptId"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .ok_or_else(|| Error::bad_request("Invalid attempt"))?;
        let sequence = request.data["sequence"]
            .as_u64()
            .filter(|n| *n < 512)
            .ok_or_else(|| Error::bad_request("Invalid sequence"))?;
        let signal = &request.data["signal"];
        match signal["type"].as_str() {
            Some("description")
                if [Some("offer"), Some("answer")]
                    .contains(&signal["description"]["type"].as_str())
                    && signal["description"]["sdp"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && s.len() <= 256 * 1024) => {}
            Some("candidate")
                if signal["candidate"]["candidate"]
                    .as_str()
                    .is_some_and(|s| s.len() <= 16 * 1024) => {}
            Some("candidates-complete") => {}
            _ => return Err(Error::bad_request("Invalid signal")),
        }
        let sender_id = room.participants[index].id.clone();
        let target = room
            .participants
            .iter()
            .find(|p| request.data["targetParticipantId"] == p.id && p.id != sender_id)
            .ok_or_else(|| Error::new(404, "Peer not found"))?
            .connection
            .clone();
        let sequences = &mut room.participants[index].sequences;
        let previous = sequences
            .iter()
            .find(|(a, _)| a == attempt)
            .map(|(_, n)| *n);
        if previous.is_some_and(|n| sequence <= n) {
            return Ok(json!("OK"));
        }
        if sequence != previous.map_or(0, |n| n + 1) {
            return Err(Error::new(409, "Signals must be sequential"));
        }
        target.send(
            &request.path,
            "LIVE",
            json!({"action":"signal", "sessionId":room.id,"fromParticipantId":sender_id,
            "attemptId":attempt,"sequence":sequence,"signal":signal}),
        )?;
        if let Some((_, n)) = sequences.iter_mut().find(|(a, _)| a == attempt) {
            *n = sequence;
        } else {
            sequences.push_back((attempt.into(), sequence));
            if sequences.len() > 16 {
                sequences.pop_front();
            }
        }
        Ok(json!("OK"))
    }
}
impl Router {
    pub fn live_room(self, path: &str, room: LiveRoom) -> Self {
        assert!(room.max_rooms > 0 && room.ice_servers.len() <= 16);
        self.route(Method::Live, path, move |request| {
            let room = room.clone();
            async move { room.handle(request).await }
        })
    }
}
struct Room {
    id: String,
    participants: Vec<Participant>,
}
struct Participant {
    id: String,
    connection: Connection,
    stop: CancellationToken,
    sequences: VecDeque<(String, u64)>,
}
impl Drop for Participant {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}
fn remove(rooms: &mut HashMap<String, Room>, path: &str, member_id: &str, reason: &str) {
    let Some(room) = rooms.get_mut(path) else {
        return;
    };
    room.participants.retain(|p| p.id != member_id);
    for peer in &room.participants {
        let _ = peer.connection.send(path, "LIVE", json!({"action":"peer-left", "sessionId":room.id,"participantId":member_id,"reason":reason}));
    }
    if room.participants.is_empty() {
        rooms.remove(path);
    }
}

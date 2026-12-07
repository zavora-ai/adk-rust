//! The public event hub: what Zarvis is doing on the v4 mission, fanned out to every open `/events` stream.

use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;
use tokio::sync::{RwLock, broadcast};

use crate::model::{MindState, MissionStatus};

#[derive(Debug, Clone)]
pub struct Event {
    pub name: &'static str,
    pub data: Value,
}

impl Event {
    pub fn new(name: &'static str, data: impl Serialize) -> Self {
        Self { name, data: serde_json::to_value(data).unwrap_or(Value::Null) }
    }
}

/// Broadcasts mission events and remembers the latest mind state and mission status, so a new subscriber starts
/// from the present instead of a blank core.
#[derive(Clone)]
pub struct Hub {
    tx: broadcast::Sender<Event>,
    mind: Arc<RwLock<MindState>>,
    mission: Arc<RwLock<Option<MissionStatus>>>,
}

impl Hub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(512);
        Self {
            tx,
            mind: Arc::new(RwLock::new(MindState::idle("Starting the v4 mission"))),
            mission: Arc::new(RwLock::new(None)),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.tx.subscribe()
    }

    pub fn send(&self, name: &'static str, data: impl Serialize) {
        // No subscribers is the normal state between visits.
        let _ = self.tx.send(Event::new(name, data));
    }

    pub async fn set_mind(&self, mind: MindState) {
        *self.mind.write().await = mind.clone();
        self.send("mind", mind);
    }

    pub async fn mind(&self) -> MindState {
        self.mind.read().await.clone()
    }

    pub async fn set_mission(&self, status: MissionStatus) {
        *self.mission.write().await = Some(status.clone());
        self.send("mission", status);
    }

    pub async fn mission(&self) -> Option<MissionStatus> {
        self.mission.read().await.clone()
    }

    pub fn spark(&self, text: impl Into<String>) {
        self.send("spark", serde_json::json!({ "text": text.into() }));
    }
}

impl Default for Hub {
    fn default() -> Self {
        Self::new()
    }
}

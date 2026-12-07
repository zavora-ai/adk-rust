//! Wire types shared by the store, the HTTP API and the event streams (`docs/api.md`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Modes {
    pub text: bool,
    pub voice: bool,
    pub visual: bool,
}

impl Modes {
    pub fn any(&self) -> bool {
        self.text || self.voice || self.visual
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub id: String,
    pub name: String,
    pub email: String,
    pub modes: Modes,
    pub recording_ack: bool,
    pub credits: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MindMode {
    Idle,
    Listening,
    Speaking,
    Thinking,
    Acting,
    Delegating,
    Waiting,
    Paused,
}

#[derive(Debug, Clone, Serialize)]
pub struct MindState {
    pub mode: MindMode,
    pub mind: Option<&'static str>,
    pub tools: Vec<String>,
    pub members: Vec<String>,
    pub label: String,
}

impl MindState {
    pub fn idle(label: impl Into<String>) -> Self {
        Self { mode: MindMode::Idle, mind: None, tools: Vec::new(), members: Vec::new(), label: label.into() }
    }

    pub fn deep(mode: MindMode, label: impl Into<String>) -> Self {
        Self { mode, mind: Some("deep"), tools: Vec::new(), members: Vec::new(), label: label.into() }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Decision {
    Pending,
    Adopted,
    Rejected,
    Parked,
    MaintainerAdopted,
    MaintainerRejected,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Adopted => "adopted",
            Self::Rejected => "rejected",
            Self::Parked => "parked",
            Self::MaintainerAdopted => "maintainerAdopted",
            Self::MaintainerRejected => "maintainerRejected",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "adopted" => Self::Adopted,
            "rejected" => Self::Rejected,
            "parked" => Self::Parked,
            "maintainerAdopted" => Self::MaintainerAdopted,
            "maintainerRejected" => Self::MaintainerRejected,
            _ => Self::Pending,
        }
    }

    /// Rejected submissions stay private to their author; every other settled decision is public.
    pub fn is_public(self) -> bool {
        !matches!(self, Self::Pending | Self::Rejected)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Submission {
    pub id: i64,
    pub kind: String,
    pub sprint: Option<i64>,
    pub title: Option<String>,
    pub body: String,
    pub author: String,
    #[serde(skip)]
    pub account_id: String,
    pub status: Decision,
    pub reason: Option<String>,
    pub reply: Option<String>,
    pub backlog_id: Option<i64>,
    pub created_at: String,
    pub decided_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MissionStatus {
    pub phase: String,
    pub step: String,
    pub progress: f64,
    pub sprint: Option<i64>,
    pub next_sprint_at: Option<String>,
    pub spent_usd_today: f64,
    pub daily_cap_usd: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedItem {
    pub id: i64,
    pub at: String,
    pub kind: String,
    pub title: String,
    pub detail: Option<String>,
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SprintSummary {
    pub n: i64,
    pub goal: String,
    pub status: String,
    pub items: i64,
    pub done: i64,
    pub comments: i64,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Epic {
    pub id: String,
    pub title: String,
    pub why: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BacklogItem {
    pub id: i64,
    pub epic: String,
    pub title: String,
    pub detail: String,
    pub origin: String,
    pub status: String,
    pub priority: i64,
    pub sprint: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResearchNote {
    pub id: i64,
    pub track: String,
    pub title: String,
    pub markdown: String,
    pub sources: Vec<String>,
    pub at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Deliverable {
    pub id: i64,
    pub backlog_id: Option<i64>,
    pub kind: String,
    pub title: String,
    pub markdown: String,
    pub at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishRequest {
    pub id: i64,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub status: String,
    pub requested_at: String,
    pub decided_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub title: String,
    pub summary: String,
    pub markdown: String,
    pub epics: Vec<Epic>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub proposals_per_day: i64,
    pub comments_per_day: i64,
    pub max_body_chars: usize,
    pub signup_credits: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryLine {
    pub role: String,
    pub text: String,
    pub at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    pub id: String,
    pub started_at: String,
    pub channel: String,
    pub lines: Vec<HistoryLine>,
}

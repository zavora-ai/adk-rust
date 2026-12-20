//! Request shapes the Managed Agents client sends, captured from a local server.
//!
//! Run with:
//! ```bash
//! cargo test -p adk-anthropic --features managed-agents --test managed_agents_requests
//! ```

#![cfg(feature = "managed-agents")]

use adk_anthropic::managed_agents::{
    CreateEnvironmentParams, CreateMemoryStoreParams, DeploymentParams, DeploymentSchedule,
    ListDeploymentRunsParams, ListDeploymentsParams, ManagedAgentsClient, NO_HEARTBEAT,
    PollWorkParams, ToolConfig, UpdateAgentParams, UpdateCredentialParams, UpdateEnvironmentParams,
    UpdateMemoryParams, UpdateSessionParams,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

/// A request the local server received.
struct Captured {
    request_line: String,
    /// The request line and headers.
    head: String,
    /// Each `anthropic-beta` header value, in the order sent.
    betas: Vec<String>,
    body: Value,
}

/// Serves one request with `response` and reports what it received.
async fn capture_one(response: Value) -> (String, oneshot::Receiver<Captured>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0_u8; 4096];
        let (head, body) = loop {
            let read = socket.read(&mut buffer).await.unwrap();
            request.extend_from_slice(&buffer[..read]);
            let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") else {
                continue;
            };
            let head = String::from_utf8_lossy(&request[..end]).to_string();
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap_or_default();
            if read == 0 || request.len() >= end + 4 + length {
                break (head, request[end + 4..end + 4 + length].to_vec());
            }
        };
        let reply_body = response.to_string();
        let reply = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply_body}",
            reply_body.len()
        );
        socket.write_all(reply.as_bytes()).await.unwrap();
        let request_line = head.lines().next().unwrap_or_default().to_string();
        let betas = head
            .lines()
            .filter_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("anthropic-beta").then(|| value.trim().to_string())
            })
            .collect();
        let body =
            if body.is_empty() { Value::Null } else { serde_json::from_slice(&body).unwrap() };
        let _ = sender.send(Captured { request_line, head, betas, body });
    });
    (format!("http://{address}"), receiver)
}

fn client(base_url: &str) -> ManagedAgentsClient {
    ManagedAgentsClient::new("test-key").unwrap().with_base_url(base_url).unwrap()
}

#[tokio::test]
async fn update_credential_posts_to_the_credential() {
    let (base_url, sent) =
        capture_one(json!({"id": "vcrd_1", "type": "vault_credential", "vault_id": "vlt_1"})).await;

    let credential = client(&base_url)
        .update_credential(
            "vlt_1",
            "vcrd_1",
            UpdateCredentialParams { auth: json!({"type": "static_bearer", "token": "new"}) },
        )
        .await
        .unwrap();

    let Captured { request_line, body, .. } = sent.await.unwrap();
    assert_eq!(request_line, "POST /v1/vaults/vlt_1/credentials/vcrd_1 HTTP/1.1");
    assert_eq!(body, json!({"auth": {"type": "static_bearer", "token": "new"}}));
    assert_eq!(credential.id, "vcrd_1");
}

#[tokio::test]
async fn update_memory_posts_to_the_memory() {
    let (base_url, sent) = capture_one(json!({"id": "mem_1", "type": "memory"})).await;

    client(&base_url)
        .update_memory(
            "memstore_1",
            "mem_1",
            UpdateMemoryParams {
                content: None,
                path: Some("/archive/notes.md".into()),
                precondition: None,
            },
        )
        .await
        .unwrap();

    let Captured { request_line, betas, body, .. } = sent.await.unwrap();
    assert_eq!(request_line, "POST /v1/memory_stores/memstore_1/memories/mem_1 HTTP/1.1");
    assert_eq!(betas, ["agent-memory-2026-07-22"]);
    assert_eq!(body, json!({"path": "/archive/notes.md"}));
}

/// The API answers 400 to a memory store call that carries the managed-agents beta as well.
#[tokio::test]
async fn memory_store_calls_send_only_the_agent_memory_beta() {
    let (base_url, sent) = capture_one(json!({"id": "memstore_1", "name": "notes"})).await;

    client(&base_url)
        .create_memory_store(CreateMemoryStoreParams { name: "notes".into(), description: None })
        .await
        .unwrap();

    let Captured { request_line, betas, body, .. } = sent.await.unwrap();
    assert_eq!(request_line, "POST /v1/memory_stores HTTP/1.1");
    assert_eq!(betas, ["agent-memory-2026-07-22"]);
    assert_eq!(body, json!({"name": "notes"}));

    let (base_url, sent) = capture_one(json!({"data": []})).await;
    client(&base_url).list_memory_versions("memstore_1").await.unwrap();
    let Captured { request_line, betas, .. } = sent.await.unwrap();
    assert_eq!(request_line, "GET /v1/memory_stores/memstore_1/memory_versions HTTP/1.1");
    assert_eq!(betas, ["agent-memory-2026-07-22"]);
}

#[tokio::test]
async fn default_cloud_environment_denies_network_egress() {
    let (base_url, sent) = capture_one(json!({"id": "env_1", "name": "sandbox"})).await;

    client(&base_url).create_environment(CreateEnvironmentParams::cloud("sandbox")).await.unwrap();

    let Captured { request_line, betas, body, .. } = sent.await.unwrap();
    assert_eq!(request_line, "POST /v1/environments HTTP/1.1");
    assert_eq!(betas, ["managed-agents-2026-04-01"]);
    assert_eq!(
        body,
        json!({
            "name": "sandbox",
            "config": {
                "type": "cloud",
                "networking": {
                    "type": "limited",
                    "allowed_hosts": [],
                    "allow_package_managers": false,
                    "allow_mcp_servers": false
                }
            }
        })
    );
}

#[test]
fn environment_networking_is_widened_only_on_request() {
    assert_eq!(
        CreateEnvironmentParams::cloud_limited("api", ["api.example.com"]).config["networking"],
        json!({
            "type": "limited",
            "allowed_hosts": ["api.example.com"],
            "allow_package_managers": false,
            "allow_mcp_servers": false
        })
    );
    assert_eq!(
        CreateEnvironmentParams::cloud_unrestricted("open").config["networking"],
        json!({"type": "unrestricted"})
    );
}

#[test]
fn agent_toolset_enables_web_tools_only_on_request() {
    let web_off = json!([
        {"name": "web_fetch", "enabled": false},
        {"name": "web_search", "enabled": false}
    ]);
    assert_eq!(
        ToolConfig::agent_toolset(),
        json!({"type": "agent_toolset_20260401", "configs": web_off})
    );
    assert_eq!(
        ToolConfig::agent_toolset_with_policy("always_ask"),
        json!({
            "type": "agent_toolset_20260401",
            "default_config": {"permission_policy": {"type": "always_ask"}},
            "configs": web_off
        })
    );
    assert_eq!(ToolConfig::agent_toolset_with_web(), json!({"type": "agent_toolset_20260401"}));
}

#[tokio::test]
async fn update_agent_posts_only_the_fields_set() {
    let (base_url, sent) =
        capture_one(json!({"id": "agent_1", "model": {"id": "claude-sonnet-5-5"}, "version": 2}))
            .await;

    let agent = client(&base_url)
        .update_agent("agent_1", UpdateAgentParams::new().if_version(1).with_system("Be brief."))
        .await
        .unwrap();

    assert_eq!(agent.version, Some(2));
    let sent = sent.await.unwrap();
    assert_eq!(sent.request_line, "POST /v1/agents/agent_1 HTTP/1.1");
    assert_eq!(sent.body, json!({"version": 1, "system": "Be brief."}));
    assert_eq!(sent.betas, ["managed-agents-2026-04-01"]);
}

#[tokio::test]
async fn agent_versions_and_environments_list_by_page() {
    let (base_url, sent) = capture_one(json!({
        "data": [{"id": "agent_1", "model": {"id": "claude-opus-5-5", "effort": {"type": "low"}}, "version": 1}],
        "next_page": "page_2"
    }))
    .await;
    let page =
        client(&base_url).list_agent_versions("agent_1", Some("page_1"), Some(10)).await.unwrap();
    assert_eq!(page.data[0].model.id, "claude-opus-5-5");
    assert_eq!(page.next_page.as_deref(), Some("page_2"));
    assert_eq!(
        sent.await.unwrap().request_line,
        "GET /v1/agents/agent_1/versions?page=page_1&limit=10 HTTP/1.1"
    );

    let (base_url, sent) = capture_one(json!({
        "data": [{"id": "env_1", "type": "environment", "config": {"type": "self_hosted"}, "name": "workers"}],
        "next_page": null
    }))
    .await;
    let page = client(&base_url).list_environments(None, Some(5), true).await.unwrap();
    assert_eq!(page.data[0].name.as_deref(), Some("workers"));
    assert!(page.next_page.is_none());
    assert_eq!(
        sent.await.unwrap().request_line,
        "GET /v1/environments?limit=5&include_archived=true HTTP/1.1"
    );
}

#[tokio::test]
async fn session_and_environment_updates_send_their_patch() {
    let (base_url, sent) = capture_one(json!({"id": "sesn_1", "status": "idle"})).await;
    client(&base_url)
        .update_session(
            "sesn_1",
            UpdateSessionParams::new()
                .with_title("Order #1234")
                .with_agent_tools(vec![ToolConfig::agent_toolset()])
                .without_budget(),
        )
        .await
        .unwrap();
    let sent = sent.await.unwrap();
    assert_eq!(sent.request_line, "POST /v1/sessions/sesn_1 HTTP/1.1");
    assert_eq!(
        sent.body,
        json!({
            "title": "Order #1234",
            "agent": {"tools": [ToolConfig::agent_toolset()]},
            "budget": null,
        })
    );

    let (base_url, sent) = capture_one(json!({"id": "env_1", "name": "data"})).await;
    client(&base_url)
        .update_environment(
            "env_1",
            UpdateEnvironmentParams::new().with_description("Pandas and NumPy."),
        )
        .await
        .unwrap();
    let sent = sent.await.unwrap();
    assert_eq!(sent.request_line, "POST /v1/environments/env_1 HTTP/1.1");
    assert_eq!(sent.body, json!({"description": "Pandas and NumPy."}));
}

/// The response sample of Create Deployment.
fn deployment_sample() -> Value {
    json!({
        "id": "depl_011CZkZcDH3vPqd7xnEfwTai",
        "agent": {"id": "agent_011CZkYpogX7uDKUyvBTophP", "type": "agent", "version": 1},
        "archived_at": null,
        "async_tools": {"type": "disabled"},
        "created_at": "2026-03-15T10:00:00Z",
        "description": "Compiles yesterday's orders into a report every weekday morning.",
        "environment_id": "env_011CZkZ9X2dpNyB7HsEFoRfW",
        "initial_events": [{
            "content": [{"text": "Compile yesterday's orders into report.md.", "type": "text"}],
            "type": "user.message"
        }],
        "metadata": {},
        "name": "Daily order report",
        "paused_reason": null,
        "resources": [],
        "schedule": {
            "expression": "0 9 * * 1-5",
            "timezone": "America/Los_Angeles",
            "type": "cron",
            "last_run_at": "2026-03-16T16:00:09Z",
            "upcoming_runs_at": ["2026-03-17T16:00:00Z", "2026-03-18T16:00:00Z"]
        },
        "status": "active",
        "type": "deployment",
        "updated_at": "2026-03-15T10:00:00Z",
        "vault_ids": ["vlt_011CZkZDLs7fYzm1hXNPeRjv"],
        "budget": {"max_list_cost": {"amount": "2500", "currency": "USD"}, "type": "limit"}
    })
}

/// The response sample of Get Deployment Run.
fn run_sample() -> Value {
    json!({
        "id": "drun_1",
        "agent": {"id": "agent_011CZkYqphY8vELVzwCUpqiQ", "type": "agent", "version": 1},
        "created_at": "2019-12-27T18:11:19.117Z",
        "deployment_id": "depl_1",
        "error": {"message": "message", "type": "environment_archived_error"},
        "session_id": null,
        "trigger_context": {"scheduled_at": "2019-12-27T18:11:19.117Z", "type": "schedule"},
        "type": "deployment_run"
    })
}

#[tokio::test]
async fn a_deployment_is_created_with_its_schedule_and_budget() {
    let (base_url, sent) = capture_one(deployment_sample()).await;
    let deployment = client(&base_url)
        .create_deployment(
            &DeploymentParams::new(
                "Daily order report",
                "agent_011CZkYpogX7uDKUyvBTophP",
                "env_011CZkZ9X2dpNyB7HsEFoRfW",
                "Compile yesterday's orders into report.md.",
            )
            .with_schedule(DeploymentSchedule::cron("0 9 * * 1-5", "America/Los_Angeles"))
            .with_async_tools(true)
            .with_budget_usd_cents(2_500),
        )
        .await
        .unwrap();

    assert_eq!(deployment.agent.version, Some(1));
    assert_eq!(deployment.status, "active");
    let schedule = deployment.schedule.unwrap();
    assert_eq!(schedule.upcoming_runs_at.len(), 2);
    let sent = sent.await.unwrap();
    assert_eq!(sent.request_line, "POST /v1/deployments HTTP/1.1");
    assert_eq!(
        sent.body,
        json!({
            "name": "Daily order report",
            "agent": "agent_011CZkYpogX7uDKUyvBTophP",
            "environment_id": "env_011CZkZ9X2dpNyB7HsEFoRfW",
            "initial_events": [{
                "type": "user.message",
                "content": [{"type": "text", "text": "Compile yesterday's orders into report.md."}]
            }],
            "schedule": {"type": "cron", "expression": "0 9 * * 1-5", "timezone": "America/Los_Angeles"},
            "async_tools": {"type": "enabled"},
            "budget": {"type": "limit", "max_list_cost": {"amount": "2500", "currency": "USD"}}
        })
    );
}

#[tokio::test]
async fn an_update_sends_only_its_changes_and_can_clear_the_schedule() {
    let (base_url, sent) = capture_one(deployment_sample()).await;
    client(&base_url)
        .update_deployment(
            "depl_1",
            &DeploymentParams::changes().with_agent_version("agent_1", 3).without_schedule(),
        )
        .await
        .unwrap();
    let sent = sent.await.unwrap();
    assert_eq!(sent.request_line, "POST /v1/deployments/depl_1 HTTP/1.1");
    assert_eq!(
        sent.body,
        json!({"agent": {"type": "agent", "id": "agent_1", "version": 3}, "schedule": null})
    );
}

#[tokio::test]
async fn deployment_actions_post_to_their_paths_without_a_body() {
    for action in ["pause", "unpause", "archive"] {
        let (base_url, sent) = capture_one(deployment_sample()).await;
        let client = client(&base_url);
        let deployment = match action {
            "pause" => client.pause_deployment("depl_1").await,
            "unpause" => client.unpause_deployment("depl_1").await,
            _ => client.archive_deployment("depl_1").await,
        }
        .unwrap();
        assert_eq!(deployment.name, "Daily order report");
        let sent = sent.await.unwrap();
        assert_eq!(sent.request_line, format!("POST /v1/deployments/depl_1/{action} HTTP/1.1"));
        assert_eq!(sent.body, Value::Null);
    }

    let (base_url, sent) = capture_one(run_sample()).await;
    let run = client(&base_url).run_deployment("depl_1").await.unwrap();
    assert_eq!(run.error.unwrap().error_type, "environment_archived_error");
    assert!(run.session_id.is_none());
    assert_eq!(sent.await.unwrap().request_line, "POST /v1/deployments/depl_1/run HTTP/1.1");

    let (base_url, sent) = capture_one(deployment_sample()).await;
    client(&base_url).get_deployment("depl_1").await.unwrap();
    assert_eq!(sent.await.unwrap().request_line, "GET /v1/deployments/depl_1 HTTP/1.1");

    let (base_url, sent) = capture_one(run_sample()).await;
    client(&base_url).get_deployment_run("drun_1").await.unwrap();
    assert_eq!(sent.await.unwrap().request_line, "GET /v1/deployment_runs/drun_1 HTTP/1.1");
}

#[tokio::test]
async fn deployments_and_runs_filter_by_query() {
    let (base_url, sent) =
        capture_one(json!({"data": [deployment_sample()], "next_page": null})).await;
    let page = client(&base_url)
        .list_deployments(&ListDeploymentsParams::new().with_agent_id("agent_1").with_limit(10))
        .await
        .unwrap();
    assert_eq!(page.data.len(), 1);
    assert_eq!(
        sent.await.unwrap().request_line,
        "GET /v1/deployments?agent_id=agent_1&limit=10 HTTP/1.1"
    );

    let (base_url, sent) =
        capture_one(json!({"data": [run_sample()], "next_page": "page_2"})).await;
    let page = client(&base_url)
        .list_deployment_runs(
            &ListDeploymentRunsParams::new()
                .for_deployment("depl_1")
                .with_has_error(true)
                .with_trigger_type("schedule"),
        )
        .await
        .unwrap();
    assert_eq!(page.data[0].deployment_id, "depl_1");
    assert_eq!(page.next_page.as_deref(), Some("page_2"));
    assert_eq!(
        sent.await.unwrap().request_line,
        "GET /v1/deployment_runs?deployment_id=depl_1&has_error=true&trigger_type=schedule HTTP/1.1"
    );
}

/// The response sample of Poll for Work, with the session filled in.
fn work_sample() -> Value {
    json!({
        "id": "work_1",
        "acknowledged_at": null,
        "created_at": "2026-12-01T10:00:00Z",
        "data": {"id": "sesn_1", "type": "session"},
        "environment_id": "env_1",
        "latest_heartbeat_at": null,
        "metadata": {"foo": "string"},
        "secret": "work-secret",
        "started_at": null,
        "state": "queued",
        "stop_requested_at": null,
        "stopped_at": null,
        "type": "work"
    })
}

fn worker(base_url: &str) -> ManagedAgentsClient {
    ManagedAgentsClient::from_bearer_token("environment-key")
        .unwrap()
        .with_base_url(base_url)
        .unwrap()
}

#[tokio::test]
async fn a_worker_polls_with_the_environment_key_and_a_worker_id() {
    let (base_url, sent) = capture_one(work_sample()).await;
    let item = worker(&base_url)
        .poll_work("env_1", &PollWorkParams::new().with_block_ms(500).with_worker_id("worker-1"))
        .await
        .unwrap()
        .expect("a queued item");

    assert_eq!(item.session_id(), Some("sesn_1"));
    assert_eq!(item.secret.as_deref(), Some("work-secret"));
    assert!(!format!("{item:?}").contains("work-secret"));
    let sent = sent.await.unwrap();
    assert_eq!(sent.request_line, "GET /v1/environments/env_1/work/poll?block_ms=500 HTTP/1.1");
    let head = sent.head.to_ascii_lowercase();
    assert!(head.contains("authorization: bearer environment-key"));
    assert!(head.contains("anthropic-worker-id: worker-1"));
    assert!(!head.contains("x-api-key"));
}

#[tokio::test]
async fn an_empty_poll_is_none_and_the_wait_is_left_to_the_api() {
    let (base_url, _sent) = capture_one(Value::Null).await;
    assert!(worker(&base_url).poll_work("env_1", &PollWorkParams::new()).await.unwrap().is_none());

    let (base_url, sent) = capture_one(Value::Null).await;
    worker(&base_url)
        .poll_work("env_1", &PollWorkParams::new().with_block_ms(1_000))
        .await
        .unwrap();
    assert!(sent.await.unwrap().request_line.contains("block_ms=1000"));
}

#[tokio::test]
async fn a_worker_acks_and_claims_the_lease() {
    let (base_url, sent) = capture_one(work_sample()).await;
    worker(&base_url).ack_work("env_1", "work_1").await.unwrap();
    let sent = sent.await.unwrap();
    assert_eq!(sent.request_line, "POST /v1/environments/env_1/work/work_1/ack HTTP/1.1");
    assert_eq!(sent.body, Value::Null);

    let (base_url, sent) = capture_one(json!({
        "last_heartbeat": "2026-12-01T10:00:05Z",
        "lease_extended": true,
        "state": "active",
        "ttl_seconds": 60,
        "type": "work_heartbeat"
    }))
    .await;
    let beat =
        worker(&base_url).heartbeat_work("env_1", "work_1", NO_HEARTBEAT, Some(60)).await.unwrap();
    assert!(beat.lease_extended);
    assert_eq!(beat.last_heartbeat, "2026-12-01T10:00:05Z");
    assert_eq!(
        sent.await.unwrap().request_line,
        "POST /v1/environments/env_1/work/work_1/heartbeat?expected_last_heartbeat=NO_HEARTBEAT&desired_ttl_seconds=60 HTTP/1.1"
    );
}

#[test]
fn a_work_item_never_serializes_or_prints_its_credentials() {
    let mut sample = work_sample();
    sample["session_token"] = json!("tok-123");
    sample["region"] = json!("eu");
    let item: adk_anthropic::managed_agents::WorkItem = serde_json::from_value(sample).unwrap();
    assert_eq!(item.secret.as_deref(), Some("work-secret"));

    let serialized = serde_json::to_string(&item).unwrap();
    assert!(!serialized.contains("work-secret"), "{serialized}");
    let printed = format!("{item:?}");
    assert!(!printed.contains("work-secret") && !printed.contains("tok-123"), "{printed}");
    assert!(printed.contains("eu"), "{printed}");
}

# adk-deploy

Deployment manifest, bundling, and control-plane client for ADK-Rust agents.

[![Crates.io](https://img.shields.io/crates/v/adk-deploy.svg)](https://crates.io/crates/adk-deploy)
[![Documentation](https://docs.rs/adk-deploy/badge.svg)](https://docs.rs/adk-deploy)
[![License](https://img.shields.io/crates/l/adk-deploy.svg)](https://github.com/zavora-ai/adk-rust/blob/main/LICENSE)

> **Stability:** Stable — follows semantic versioning, so breaking changes wait for the next major
> release. See [STABILITY.md](https://github.com/zavora-ai/adk-rust/blob/main/STABILITY.md).

## Overview

`adk-deploy` provides everything needed to package and deploy ADK-Rust agents to a control plane:

- **Deployment manifests** — TOML-based configuration covering agent identity, build settings, scaling, health checks, deployment strategy, service bindings, secrets, telemetry, auth, guardrails, realtime, A2A, graph/HITL, plugins, skills, and interaction triggers
- **Bundle builder** — compiles the agent binary, packages it with assets into a `.tar.gz` archive, and generates SHA-256 integrity checksums
- **Control-plane client** — HTTP client for push deployments, status checks, rollbacks, promotions, secret management, and dashboard queries
- **Validation** — manifests are validated before build or push (unique bindings, secret refs, auth mode consistency, graph checkpoint requirements, trigger field completeness)
- **Deploy targets** — `targets::DeployTarget` deploys the manifest and a container image to one provider: `container` (Dockerfile, Docker Compose, Kubernetes), `agent-engine` (feature `gcp`), `ecs-express` (feature `aws`), and `azure-container-apps` (feature `azure`), each enforcing the deployment guarantees first

## Installation

```toml
[dependencies]
adk-deploy = "3.0.0"

# Or, with the Agent Engine (ReasoningEngine) deployment client:
# adk-deploy = { version = "3.0.0", features = ["gcp"] }
```

| Feature | Description |
|---------|-------------|
| `gcp` | `gcp::GcpDeployClient` for Gemini Enterprise Agent Platform ReasoningEngine BYOC deployment, and `gcp::AgentEngineTarget`; forwarded by `adk-rust` as `gcp-deploy` |
| `aws` | `aws::EcsExpressClient` and `aws::EcsExpressTarget` for Amazon ECS Express Mode, signed with SigV4 over the AWS credential chain |
| `azure` | `azure::ContainerAppsClient` and `azure::ContainerAppsTarget` for Azure Container Apps through Azure Resource Manager and `DefaultAzureCredential` |

No feature is enabled by default. 3.0.0 removes the features named after optional dependencies (`adk-core`, `adk-gcp`, `google-cloud-auth`); enable `gcp` instead.

## Manifest Format

Create an `adk-deploy.toml` in your project root:

```toml
[agent]
name = "my-agent"
binary = "my-agent"
version = "1.0.0"
description = "A production AI agent"

[build]
profile = "release"
features = ["openai", "tools"]
assets = ["prompts/", "config.yaml"]

[scaling]
minInstances = 2
maxInstances = 20
targetLatencyMs = 300
targetCpuPercent = 70

[health]
path = "/api/health"
intervalSecs = 10
timeoutSecs = 5
failureThreshold = 3

[strategy]
type = "rolling"
# type = "canary"
# trafficPercent = 10
# type = "blue-green"

[[services]]
name = "sessions"
kind = "postgres"
mode = "managed"

[[services]]
name = "memory"
kind = "pgvector"
mode = "external"
secretRef = "PGVECTOR_URL"

[[secrets]]
key = "OPENAI_API_KEY"
required = true

[[secrets]]
key = "PGVECTOR_URL"
required = true

[env]
LOG_LEVEL = "info"
OPENAI_API_KEY = { secretRef = "OPENAI_API_KEY" }

[telemetry]
otlpEndpoint = "https://otel.example.com:4317"
serviceName = "my-agent"

[auth]
mode = "bearer"
requiredScopes = ["agent:invoke"]

[guardrails]
piiRedaction = true
contentFilters = ["toxicity"]

[a2a]
enabled = true

[interaction.manual]
inputLabel = "Ask the agent"
defaultPrompt = "What can you help me with?"

[[interaction.triggers]]
id = "daily-report"
name = "Daily Report"
kind = "schedule"
cron = "0 9 * * *"
timezone = "America/New_York"
```

## Usage

### Loading and Validating a Manifest

```rust
use adk_deploy::{DeployResult, DeploymentManifest};
use std::path::Path;

fn load() -> DeployResult<DeploymentManifest> {
    // Parses the TOML and runs `DeploymentManifest::validate`
    let manifest = DeploymentManifest::from_path(Path::new("adk-deploy.toml"))?;
    println!("Agent: {} v{}", manifest.agent.name, manifest.agent.version);
    Ok(manifest)
}
```

### Building a Bundle

```rust
use adk_deploy::{BundleArtifact, BundleBuilder, DeployResult, DeploymentManifest};
use std::path::Path;

fn bundle() -> DeployResult<BundleArtifact> {
    let manifest_path = Path::new("adk-deploy.toml");
    let manifest = DeploymentManifest::from_path(manifest_path)?;
    let builder = BundleBuilder::new(manifest_path, manifest);

    let artifact = builder.build()?;
    println!("Bundle: {}", artifact.bundle_path.display());
    println!("SHA-256: {}", artifact.checksum_sha256);
    Ok(artifact)
}
```

The bundle builder:
1. Validates the manifest
2. Runs `cargo build` with the configured profile, target, and features
3. Packages the binary + manifest + assets into a `.tar.gz`
4. Writes a `.sha256` checksum file alongside the archive

### Pushing a Deployment

```rust
use adk_deploy::{
    BundleArtifact, DeployClient, DeployClientConfig, DeployResult, DeploymentManifest,
    PushDeploymentRequest,
};

async fn push(manifest: &DeploymentManifest, artifact: &BundleArtifact) -> DeployResult<()> {
    let config = DeployClientConfig::load()?;
    let client = DeployClient::new(config);

    let response = client
        .push_deployment(&PushDeploymentRequest {
            workspace_id: Some("ws-123".into()),
            environment: "production".into(),
            manifest: manifest.clone(),
            bundle_path: artifact.bundle_path.to_string_lossy().into(),
            checksum_sha256: artifact.checksum_sha256.clone(),
            binary_path: None,
        })
        .await?;

    println!("Deployed: {}", response.deployment.id);
    Ok(())
}
```

### Deployment Operations

```rust
use adk_deploy::{DeployClient, DeployResult};

async fn operate(client: &DeployClient) -> DeployResult<()> {
    // Check status
    let status = client.status("production", Some("my-agent")).await?;

    // View history
    let history = client.history("production", Some("my-agent")).await?;

    // Rollback
    let rolled_back = client.rollback("deploy-id-123").await?;

    // Promote (canary → full)
    let promoted = client.promote("deploy-id-123").await?;

    // Dashboard overview
    let dashboard = client.dashboard().await?;
    Ok(())
}
```

### Secret Management

```rust
use adk_deploy::{DeployClient, DeployResult, SecretSetRequest};

async fn secrets(client: &DeployClient) -> DeployResult<()> {
    // Set a secret
    client
        .set_secret(&SecretSetRequest {
            environment: "production".into(),
            key: "OPENAI_API_KEY".into(),
            value: std::env::var("OPENAI_API_KEY").unwrap_or_default(),
        })
        .await?;

    // List secrets (keys only, values never returned)
    let secrets = client.list_secrets("production").await?;

    // Delete a secret
    client.delete_secret("production", "OLD_KEY").await?;
    Ok(())
}
```

## Manifest Sections

| Section | Purpose |
|---------|---------|
| `agent` | Name, binary, version, description |
| `build` | Profile, target triple, features, system deps, assets |
| `scaling` | Min/max instances, latency/CPU/concurrency targets |
| `health` | Health check path, interval, timeout, failure threshold |
| `strategy` | Rolling, blue-green, or canary with traffic percentage |
| `services` | Service bindings (postgres, redis, sqlite, mongodb, neo4j, firestore, pgvector, MCP, checkpoints) |
| `secrets` | Secret key declarations with required flag |
| `env` | Environment variables (plain values or secret refs) |
| `telemetry` | OTLP endpoint, service name, resource attributes |
| `auth` | Auth mode (disabled/bearer/OIDC), scopes, issuer, JWKS |
| `guardrails` | PII redaction, content filters |
| `realtime` | Realtime features (openai, gemini, vertex-live, livekit) |
| `a2a` | Agent-to-Agent protocol toggle |
| `graph` | Checkpoint binding, HITL toggle |
| `plugins` | Plugin references |
| `skills` | Skills directory, hot reload |
| `interaction` | Manual input config, webhook/schedule/event triggers |
| `source` | Source metadata: kind, project ID and project name |
| `targets` | One `[targets.<name>]` table of settings per deploy target |

## Service Binding Kinds

| Kind | Description |
|------|-------------|
| `in-memory` | In-memory (dev/test only) |
| `postgres` | PostgreSQL sessions |
| `redis` | Redis sessions |
| `sqlite` | SQLite sessions |
| `mongo-db` | MongoDB sessions |
| `neo4j` | Neo4j sessions |
| `firestore` | Firestore sessions |
| `pgvector` | PostgreSQL + pgvector memory |
| `redis-memory` | Redis memory |
| `mongo-memory` | MongoDB memory |
| `neo4j-memory` | Neo4j memory |
| `artifact-storage` | Binary artifact storage |
| `mcp-server` | MCP server connection |
| `checkpoint-postgres` | Graph checkpoint (PostgreSQL) |
| `checkpoint-redis` | Graph checkpoint (Redis) |

## Deployment Strategies

| Strategy | Description |
|----------|-------------|
| `rolling` | Gradual instance replacement (default) |
| `blue-green` | Full parallel deployment, instant switch |
| `canary` | Route `trafficPercent` to new version, promote or rollback |

## Error Handling

All operations return `DeployResult<T>` with structured `DeployError` variants:

```rust
use adk_deploy::{DeployError, DeployResult, DeploymentManifest};

fn explain(result: DeployResult<DeploymentManifest>) -> String {
    match result {
        Ok(manifest) => format!("loaded {}", manifest.agent.name),
        Err(DeployError::ManifestNotFound { path }) => format!("missing {}", path.display()),
        Err(DeployError::ManifestParse { message }) => format!("TOML error: {message}"),
        Err(DeployError::InvalidManifest { message }) => format!("validation failed: {message}"),
        Err(DeployError::BundleBuild { message }) => format!("cargo build failed: {message}"),
        Err(DeployError::Client { message }) => format!("control plane error: {message}"),
        Err(DeployError::Config { message }) => format!("config error: {message}"),
        Err(DeployError::Io(error)) => format!("I/O error: {error}"),
        Err(DeployError::Http(error)) => format!("HTTP error: {error}"),
    }
}
```

## Client Configuration

The client config is stored at `adk-deploy/config.json` under the platform configuration
directory (`DeployClientConfig::default_path`): `~/.config/adk-deploy/config.json` on Linux and
`~/Library/Application Support/adk-deploy/config.json` on macOS.

```json
{
  "endpoint": "https://deploy.example.com",
  "token": "...",
  "workspaceId": "ws-123"
}
```

Load with `DeployClientConfig::load()` (defaults to `http://127.0.0.1:8090` if no config exists).

## Deploy targets

`targets::DeployTarget` deploys a manifest and a container image to one provider. Every target
derives a `targets::RuntimeSpec` first, which refuses a manifest that breaks a deployment
guarantee: a literal secret, no declared session store, a `managed` binding on a target that
provisions no stores, SQLite beyond one replica, or public ingress without `[auth]`.

| Target | Type | Feature |
|--------|------|---------|
| `container` | `targets::container::ContainerTarget` — `Dockerfile`, `compose.yaml`, `kubernetes.yaml` | none |
| `agent-engine` | `gcp::AgentEngineTarget` — Agent Engine ReasoningEngine | `gcp` |
| `ecs-express` | `aws::EcsExpressTarget` — Amazon ECS Express Mode service | `aws` |
| `azure-container-apps` | `azure::ContainerAppsTarget` — Azure Container Apps app | `azure` |

```rust
use adk_deploy::DeploymentManifest;
use adk_deploy::targets::container::ContainerTarget;
use adk_deploy::targets::{DeployRequest, DeployTarget};
use std::path::Path;

async fn plan() -> adk_deploy::DeployResult<()> {
    let manifest = DeploymentManifest::from_path(Path::new("adk-deploy.toml"))?;
    let target = ContainerTarget::from_manifest(".", &manifest)?;
    let plan = target.plan(&DeployRequest::new(manifest, "ghcr.io/acme/support:1.0.0"))?;
    target.write_files(&plan).await?;
    for warning in &plan.runtime.warnings {
        println!("warning: {warning}");
    }
    Ok(())
}
```

Each target reads its `[targets.<name>]` table, and sets the deploy contract variables
(`targets::contract`) on the container: `PORT`, `BIND_HOST`, `ADK_ALLOWED_HOSTS`,
`ADK_SERVICE_<NAME>_URL` for each binding, and `ADK_AUTH_*`. `targets::verify_endpoint` checks a
deployed agent's health path and that it refuses unauthenticated calls.
`cargo adk deploy --target <name>` drives all of it; see
[Deploy Targets](https://github.com/zavora-ai/adk-rust/blob/main/docs/official_docs/deployment/deploy-targets.md).

## Agent Engine deployment (feature `gcp`)

The `gcp` feature adds `gcp::GcpDeployClient`, a minimal ADC-authenticated
client for deploying BYOC containers as Gemini Enterprise Agent Platform
ReasoningEngines — exactly four operations: create, poll, get, delete.

```rust
use adk_deploy::gcp::{CreateReasoningEngineRequest, GcpDeployClient, GcpDeployConfig};

async fn deploy() -> adk_deploy::DeployResult<()> {
    let client =
        GcpDeployClient::new_with_adc(GcpDeployConfig::new("my-project", "us-central1"))?;
    let request = CreateReasoningEngineRequest::byoc(
        "my-agent",
        "us-central1-docker.pkg.dev/my-project/agents/my-agent:latest",
    );
    let operation = client.create_reasoning_engine(&request).await?;
    let engine = client.wait_for_operation(operation).await?;
    let _ = engine;
    Ok(())
}
```

Building and pushing the image is Cloud Build's job:

```bash
gcloud builds submit --tag us-central1-docker.pkg.dev/my-project/agents/my-agent:latest
```

## Related Crates

- [adk-rust](https://crates.io/crates/adk-rust) — Umbrella crate
- [adk-server](https://crates.io/crates/adk-server) — REST API and A2A server
- [adk-cli](https://crates.io/crates/adk-cli) — CLI with `deploy` subcommands

## License

Apache-2.0

## Part of ADK-Rust

This crate is part of the [ADK-Rust](https://adk-rust.com) framework for building AI agents in Rust.

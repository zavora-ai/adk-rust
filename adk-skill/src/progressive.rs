//! Google ADK-style progressive disclosure for skills.
//!
//! [`SkillToolset`] exposes a small, always-available tool surface:
//!
//! - **L1** [`list_skills`](ListSkillsTool): names and descriptions only.
//! - **L2** [`load_skill`](LoadSkillTool): instructions and frontmatter for one skill.
//! - **L3** [`load_skill_resource`](LoadSkillResourceTool): a single bundled resource.
//!
//! Loading a skill records its content ID and hash in agent-scoped session state.
//! Business tools declared by `allowed-tools` become visible only after that
//! activation is persisted and the runtime begins the next model turn. This is
//! intentionally compatible with Google ADK's `SkillToolset`, while retaining
//! ADK-Rust's strict [`ValidationMode`] and content-hash provenance guarantees.

use crate::{SkillDocument, SkillIndex, SkillSummary, ToolRegistry, ValidationMode};
use adk_core::{
    AdkError, Content, LlmRequest, ReadonlyContext, Result, Tool, ToolContext, Toolset,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

#[cfg(feature = "vertex-skill-registry")]
use crate::registry::{SkillContent, SkillRegistryClient, SkillSearchTool};
#[cfg(feature = "vertex-skill-registry")]
use std::collections::{BTreeMap, HashMap};
#[cfg(feature = "vertex-skill-registry")]
use tokio::sync::RwLock;

const STATE_KEY_PREFIX: &str = "skill:active:";
#[cfg(feature = "vertex-skill-registry")]
const MAX_REMOTE_CACHE_INVOCATIONS: usize = 16;

/// How many model responses' activations are kept while their results are on the way to the
/// session. Each is dropped by the agent's next model turn; the cap bounds those of runs that
/// ended first.
const MAX_PENDING_ACTIVATIONS: usize = 256;

const LIST_SKILLS_TOOL_NAME: &str = "list_skills";
const LOAD_SKILL_TOOL_NAME: &str = "load_skill";
const LOAD_SKILL_RESOURCE_TOOL_NAME: &str = "load_skill_resource";
const RUN_SKILL_SCRIPT_TOOL_NAME: &str = "run_skill_script";

/// Builds the progressive-skill instructions injected into an LLM request.
///
/// This mirrors Google ADK Python's `_build_skill_system_instruction`: the
/// text follows the tools actually exposed by the host, rather than assuming
/// every skill capability is available.
///
/// `script_execution_enabled` must only be `true` when the host exposes a
/// matching `run_skill_script` tool. ADK-Rust currently reads bundled scripts
/// but does not execute them, so [`SkillToolset`] passes `false`.
///
/// # Example
///
/// ```rust
/// use adk_skill::build_skill_system_instruction;
///
/// let instruction = build_skill_system_instruction(
///     Some("workspace"),
///     Some(&["list_skills", "load_skill"]),
///     None,
///     false,
/// );
/// assert!(instruction.contains("`workspace_load_skill`"));
/// assert!(instruction.contains("`workspace_load_skill_resource`"));
/// assert!(!instruction.contains("The `workspace_load_skill_resource` tool is for viewing"));
/// ```
pub fn build_skill_system_instruction(
    prefix: Option<&str>,
    allowed_tools: Option<&[&str]>,
    skills_folder: Option<&Path>,
    script_execution_enabled: bool,
) -> String {
    let prefix = prefix.map_or(String::new(), |prefix| format!("{prefix}_"));
    let tool_is_available =
        |tool_name| allowed_tools.is_none_or(|tools| tools.contains(&tool_name));
    let can_load_skill = tool_is_available(LOAD_SKILL_TOOL_NAME);
    let can_load_resource = tool_is_available(LOAD_SKILL_RESOURCE_TOOL_NAME);
    let can_run_script = script_execution_enabled && tool_is_available(RUN_SKILL_SCRIPT_TOOL_NAME);
    let scripts_bullet = if can_run_script {
        "- **scripts/** (Optional): Executable scripts that can be run via bash.\n\n".to_string()
    } else if can_load_resource {
        format!(
            "- **scripts/** (Optional): Scripts bundled with the skill. You cannot run them; use `{}{}` to read one and follow it yourself.\n\n",
            prefix, LOAD_SKILL_RESOURCE_TOOL_NAME
        )
    } else {
        "- **scripts/** (Optional): Scripts bundled with the skill.\n\n".to_string()
    };
    let mut steps = Vec::new();
    if can_load_skill {
        steps.push(format!(
            "If a skill seems relevant to the current user query, you MUST use the `{}{}` tool with `skill_name=\"<SKILL_NAME>\"` to read its full instructions before proceeding.",
            prefix, LOAD_SKILL_TOOL_NAME
        ));
        steps.push("Once you have read the instructions, follow them exactly as documented before replying to the user. For example, if the instruction lists multiple steps, make sure you complete all of them in order.".to_string());
    }
    if can_load_resource {
        steps.push(format!(
            "The `{}{}` tool is for viewing files within a skill's directory (e.g., `references/*`, `assets/*`, `scripts/*`). It is ONLY for skill-bundled files — do NOT use it to access documents or files provided by the user at runtime. Do NOT use other tools to access skill files.",
            prefix, LOAD_SKILL_RESOURCE_TOOL_NAME
        ));
        if can_load_skill {
            steps.push(format!(
                "If `{}{}` reports that a skill must be loaded first, call `{}{}` for that skill, then retry the resource request once. For any other resource error, do not retry any path; report the error to the user and stop.",
                prefix, LOAD_SKILL_RESOURCE_TOOL_NAME, prefix, LOAD_SKILL_TOOL_NAME
            ));
        } else {
            steps.push(format!(
                "If `{}{}` returns an error, do not retry any path. Report the error to the user and stop.",
                prefix, LOAD_SKILL_RESOURCE_TOOL_NAME
            ));
        }
    }
    if can_run_script {
        let view_before_running = if can_load_resource {
            format!(
                " Use `{}{}` to view script content first if needed.",
                prefix, LOAD_SKILL_RESOURCE_TOOL_NAME
            )
        } else {
            String::new()
        };
        steps.push(format!(
            "Use `{}{}` to run scripts from a skill's `scripts/` directory.{view_before_running}",
            prefix, RUN_SKILL_SCRIPT_TOOL_NAME
        ));
        steps.push(format!(
            "If `{}{}` returns an error (for example `SCRIPT_NOT_FOUND`), do not retry the same script or guess a different script path. Report the error to the user and stop.",
            prefix, RUN_SKILL_SCRIPT_TOOL_NAME
        ));
    }
    if can_load_skill {
        steps.push(format!(
            "Loading a skill only retrieves its instructions; it does NOT complete your turn. After a `{}{}` call returns, continue in the SAME turn: call whatever tools the skill's steps require (search, data retrieval, render), then write your reply. Never end your turn with an empty response right after loading a skill.",
            prefix, LOAD_SKILL_TOOL_NAME
        ));
    }
    if can_run_script && let Some(folder) = skills_folder {
        let folder = folder.to_string_lossy();
        steps.push(format!(
            "NOTE ON ENVIRONMENT EXECUTION: When using `{}{}` with the `command` parameter, all skill resources (including scripts and assets) are materialized in the execution environment under `{}/<skill_name>/`. Always specify file and script paths relative to or starting with `{}/<skill_name>/` (e.g., `{}/<skill_name>/scripts/<script_name>`).",
            prefix, RUN_SKILL_SCRIPT_TOOL_NAME, folder, folder, folder
        ));
    }

    let mut instruction = format!(
        "You can use specialized 'skills' to help you with complex tasks. You MUST use the skill tools to interact with these skills.\n\nSkills are folders of instructions and resources that extend your capabilities for specialized tasks. Each skill folder contains:\n- **SKILL.md** (required): The main instruction file with skill metadata and detailed markdown instructions.\n- **references/** (Optional): Additional documentation or examples for skill usage.\n- **assets/** (Optional): Templates, scripts or other resources used by the skill.\n\n{scripts_bullet}This is very important:\n\n{}",
        steps
            .iter()
            .enumerate()
            .map(|(index, step)| format!("{}. {step}\n", index + 1))
            .collect::<String>()
    );
    if let Some(allowed_tools) = allowed_tools {
        let banned = [
            RUN_SKILL_SCRIPT_TOOL_NAME,
            LOAD_SKILL_RESOURCE_TOOL_NAME,
            LOAD_SKILL_TOOL_NAME,
            LIST_SKILLS_TOOL_NAME,
        ]
        .into_iter()
        .filter(|tool_name| !allowed_tools.contains(tool_name))
        .map(|tool_name| format!("`{prefix}{tool_name}`"))
        .collect::<Vec<_>>();
        if !banned.is_empty() {
            instruction.push_str(&format!(
                "\n\nNote: The following tools are NOT available: {}. Do NOT call them. After loading a skill (if available), apply its instructions in context and write your final reply as normal model text. Never wrap the user-facing answer inside a tool call.\n",
                banned.join(", ")
            ));
        }
    }
    instruction
}

/// Default progressive-skill instruction for ADK-Rust's supported discovery
/// and resource-reading tools.
pub static DEFAULT_SKILL_SYSTEM_INSTRUCTION: LazyLock<String> =
    LazyLock::new(|| build_skill_system_instruction(None, None, None, false));

/// Rules for reading bundled skill resources.
///
/// [`ActivatedOnly`](Self::ActivatedOnly) is the default: a model must load a
/// skill before inspecting its auxiliary files. [`GoogleCompatible`](Self::GoogleCompatible)
/// is an explicit opt-in for hosts that need Google ADK Python interoperability.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ResourceAccessPolicy {
    /// Require an earlier successful `load_skill` call for this agent.
    #[default]
    ActivatedOnly,
    /// Permit direct reads of a known skill, matching Google ADK Python.
    GoogleCompatible,
}

/// Serialized activation provenance retained in agent-scoped session state.
///
/// The content hash pins an activation to the exact skill revision the model
/// loaded. When a skill is edited or removed, [`SkillToolset`] discards the
/// stale record rather than silently retaining its tools or resources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivatedSkill {
    /// Content-addressed document ID.
    pub skill_id: String,
    /// Canonical skill name.
    pub name: String,
    /// Content hash captured at activation time.
    pub hash: String,
    /// Source-specific address used to reload the skill.
    ///
    /// Local skills use their canonical name. Registry-backed skills retain
    /// their fully-qualified resource name so a frontmatter name change does
    /// not prevent a later model turn from validating the activation. Older
    /// serialized activations omit this field and fall back to [`Self::name`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Configuration for [`SkillToolset`].
///
/// Defaults require resource activation while retaining bounded
/// instruction/resource output and strict declared-tool validation. Set
/// [`ResourceAccessPolicy::GoogleCompatible`] only when direct reads are
/// required for interoperability.
///
/// # Example
///
/// ```rust
/// use adk_skill::{ResourceAccessPolicy, SkillToolsetConfig};
///
/// let config = SkillToolsetConfig {
///     resource_access: ResourceAccessPolicy::ActivatedOnly,
///     max_instruction_chars: 4_000,
///     ..SkillToolsetConfig::default()
/// };
/// assert_eq!(config.max_instruction_chars, 4_000);
/// ```
#[derive(Debug, Clone)]
pub struct SkillToolsetConfig {
    /// Whether resources require activation first.
    pub resource_access: ResourceAccessPolicy,
    /// Reject or tolerate skills whose declared business tools cannot be resolved.
    pub validation_mode: ValidationMode,
    /// Maximum number of active skills for one agent. Loading one more deactivates the skill
    /// loaded longest ago; `0` refuses every load.
    pub max_active_skills: usize,
    /// Maximum number of characters returned by `load_skill`.
    pub max_instruction_chars: usize,
    /// Maximum number of characters returned by `load_skill_resource`.
    pub max_resource_chars: usize,
}

impl Default for SkillToolsetConfig {
    fn default() -> Self {
        Self {
            resource_access: ResourceAccessPolicy::ActivatedOnly,
            validation_mode: ValidationMode::Strict,
            max_active_skills: 8,
            max_instruction_chars: 8_000,
            max_resource_chars: 16_000,
        }
    }
}

/// A context-aware toolset implementing L1/L2/L3 progressive disclosure.
///
/// Register this type with an [`adk_core::Toolset`] consumer, such as an
/// `LlmAgentBuilder::toolset` integration. It always contributes the three
/// discovery/loading tools. After `load_skill` succeeds, a subsequent call to
/// [`Toolset::tools`] additionally returns that skill's validated
/// `allowed-tools` from the supplied [`ToolRegistry`].
///
/// This is opt-in; it does not alter the behavior of [`crate::SkillInjector`]
/// or [`crate::ContextCoordinator`].
///
/// # Example
///
/// ```rust,ignore
/// use adk_agent::LlmAgentBuilder;
/// use adk_skill::{SkillToolset, SkillToolsetConfig, load_skill_index};
/// use std::sync::Arc;
///
/// let index = Arc::new(load_skill_index(".")?);
/// let skills = SkillToolset::new(index, Arc::new(tool_registry), SkillToolsetConfig::default());
/// let agent = LlmAgentBuilder::new("assistant")
///     .model(model)
///     .toolset(Arc::new(skills))
///     .build()?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone)]
pub struct SkillToolset {
    index: Arc<SkillIndex>,
    tool_registry: Arc<dyn ToolRegistry>,
    config: SkillToolsetConfig,
    pending: Arc<Mutex<VecDeque<PendingActivations>>>,
    #[cfg(feature = "vertex-skill-registry")]
    registry_client: Option<Arc<SkillRegistryClient>>,
    #[cfg(feature = "vertex-skill-registry")]
    remote_cache: SharedRemoteSkillCache,
}

/// The skills one model response loaded. The session receives a call's activation with its
/// result, which a later call of the same response cannot read yet.
struct PendingActivations {
    run: ActivationScope,
    skills: Vec<ActivatedSkill>,
}

/// One agent's activations in one run: its invocation, branch, and state key.
#[derive(PartialEq, Eq)]
struct ActivationScope {
    invocation_id: String,
    branch: String,
    state_key: String,
}

impl ActivationScope {
    fn of(ctx: &dyn ReadonlyContext) -> Self {
        Self {
            invocation_id: ctx.invocation_id().to_string(),
            branch: ctx.branch().to_string(),
            state_key: SkillToolset::activation_state_key(ctx.acting_agent_name()),
        }
    }
}

#[cfg(feature = "vertex-skill-registry")]
#[derive(Clone)]
struct RemoteSkill {
    document: SkillDocument,
    files: BTreeMap<String, Vec<u8>>,
    locator: String,
}

#[cfg(feature = "vertex-skill-registry")]
type RemoteSkillCache = HashMap<String, HashMap<String, Arc<RemoteSkill>>>;
#[cfg(feature = "vertex-skill-registry")]
type SharedRemoteSkillCache = Arc<RwLock<RemoteSkillCache>>;

#[derive(Clone)]
enum LoadedSkill {
    Local(Arc<SkillDocument>),
    #[cfg(feature = "vertex-skill-registry")]
    Remote(Arc<RemoteSkill>),
}

impl LoadedSkill {
    fn document(&self) -> &SkillDocument {
        match self {
            Self::Local(document) => document,
            #[cfg(feature = "vertex-skill-registry")]
            Self::Remote(skill) => &skill.document,
        }
    }

    fn locator(&self) -> &str {
        match self {
            Self::Local(document) => &document.name,
            #[cfg(feature = "vertex-skill-registry")]
            Self::Remote(skill) => &skill.locator,
        }
    }

    fn resource_content(&self, requested: &str) -> Result<String> {
        match self {
            Self::Local(skill) => {
                let resource = SkillToolset::resource_path(skill, requested)?;
                fs::read_to_string(&resource).map_err(|error| {
                    AdkError::tool(format!("read skill resource '{requested}': {error}"))
                })
            }
            #[cfg(feature = "vertex-skill-registry")]
            Self::Remote(skill) => {
                SkillToolset::validate_resource_path(requested)?;
                let bytes = skill.files.get(requested).ok_or_else(|| {
                    AdkError::tool(format!(
                        "resource '{requested}' was not found in skill '{}'",
                        skill.document.name
                    ))
                })?;
                String::from_utf8(bytes.clone()).map_err(|_| {
                    AdkError::tool(format!(
                        "resource '{requested}' is binary and cannot be returned as text"
                    ))
                })
            }
        }
    }
}

impl SkillToolset {
    /// Creates a progressive skill toolset from an existing index.
    ///
    /// `tool_registry` is consulted at skill activation time and on each later
    /// model turn. This permits a host to enforce availability, authorization,
    /// or tenant-specific tool policies without placing provider logic in this
    /// crate.
    pub fn new(
        index: Arc<SkillIndex>,
        tool_registry: Arc<dyn ToolRegistry>,
        config: SkillToolsetConfig,
    ) -> Self {
        Self {
            index,
            tool_registry,
            config,
            pending: Arc::default(),
            #[cfg(feature = "vertex-skill-registry")]
            registry_client: None,
            #[cfg(feature = "vertex-skill-registry")]
            remote_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Enables lazy loading and semantic discovery from Vertex Skill Registry.
    ///
    /// Remote packages are fetched only when the model calls `load_skill` or
    /// `load_skill_resource`. Each verified package is cached per invocation;
    /// the cache is discarded with the toolset, not persisted into sessions.
    /// It also adds the registry's `search_skills` tool to the L1 surface.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_skill::{SkillToolset, registry::SkillRegistryClient};
    /// use std::sync::Arc;
    ///
    /// let toolset = SkillToolset::new(index, tool_registry, config)
    ///     .with_registry_client(Arc::new(SkillRegistryClient::new_with_adc(registry_config)?));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[cfg(feature = "vertex-skill-registry")]
    #[must_use]
    pub fn with_registry_client(mut self, client: Arc<SkillRegistryClient>) -> Self {
        self.registry_client = Some(client);
        self
    }

    /// Returns the state key used to persist activations for an agent.
    ///
    /// This is public for hosts that need to inspect, migrate, or clear an
    /// activation explicitly. The agent name is part of the key so transferred
    /// or nested agents do not inherit another agent's selected skills. It is the
    /// name of the agent that owns the toolset, also when a workflow or a team
    /// runs that agent.
    pub fn activation_state_key(agent_name: &str) -> String {
        format!("{STATE_KEY_PREFIX}{agent_name}")
    }

    fn core_tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![
            Arc::new(ListSkillsTool { toolset: self.clone() }),
            Arc::new(LoadSkillTool { toolset: self.clone() }),
            Arc::new(LoadSkillResourceTool { toolset: self.clone() }),
        ]
    }

    fn summaries(&self) -> Vec<SkillSummary> {
        self.index.summaries()
    }

    async fn load_skill(&self, ctx: &dyn ReadonlyContext, name: &str) -> Result<LoadedSkill> {
        if let Some(skill) = self.index.find_by_name(name) {
            return Ok(LoadedSkill::Local(Arc::new(skill.clone())));
        }

        #[cfg(feature = "vertex-skill-registry")]
        if let Some(client) = &self.registry_client {
            // The name comes from the model, and the registry request carries the agent's
            // credentials, so only this project's skills may be named.
            let own_skill = name
                .strip_prefix(client.parent_resource_name())
                .and_then(|rest| rest.strip_prefix("/skills/"))
                .unwrap_or(name);
            if crate::validate_skill_name(own_skill).is_err() {
                return Err(AdkError::tool(format!(
                    "skill '{}' was not found; registry skills are loaded by their name, such as \
                     'expense-report', from the project this agent is configured for",
                    name.escape_debug()
                )));
            }
            return Ok(LoadedSkill::Remote(
                self.fetch_remote_skill(client, ctx.invocation_id(), name).await?,
            ));
        }

        #[cfg(not(feature = "vertex-skill-registry"))]
        let _ = ctx;

        Err(AdkError::tool(format!("skill '{name}' was not found")))
    }

    #[cfg(feature = "vertex-skill-registry")]
    async fn fetch_remote_skill(
        &self,
        client: &SkillRegistryClient,
        invocation_id: &str,
        name: &str,
    ) -> Result<Arc<RemoteSkill>> {
        if let Some(skill) = self
            .remote_cache
            .read()
            .await
            .get(invocation_id)
            .and_then(|skills| skills.get(name))
            .cloned()
        {
            return Ok(skill);
        }

        let content = client.fetch_skill_content(name).await?;
        let remote = Arc::new(Self::remote_skill_from_content(content)?);
        let mut cache = self.remote_cache.write().await;
        // Keep cache retention bounded even when a long-lived toolset serves
        // many invocations. Each inner map may contain aliases for one package;
        // eviction order is irrelevant because invocation caches are advisory.
        if !cache.contains_key(invocation_id)
            && cache.len() >= MAX_REMOTE_CACHE_INVOCATIONS
            && let Some(evicted) = cache.keys().next().cloned()
        {
            cache.remove(&evicted);
        }
        let entries = cache.entry(invocation_id.to_string()).or_default();
        entries.insert(name.to_string(), remote.clone());
        entries.insert(remote.document.name.clone(), remote.clone());
        Ok(remote)
    }

    #[cfg(feature = "vertex-skill-registry")]
    fn remote_skill_from_content(content: SkillContent) -> Result<RemoteSkill> {
        let document = crate::registry::load::document_from_content(&content)
            .map_err(adk_core::AdkError::from)?;
        let locator = content.skill.name;
        Ok(RemoteSkill { document, files: content.files, locator })
    }

    fn activated_skills(&self, ctx: &dyn ReadonlyContext) -> Vec<ActivatedSkill> {
        let key = Self::activation_state_key(ctx.acting_agent_name());
        ctx.state()
            .and_then(|state| state.get(&key).and_then(|value| serde_json::from_value(value).ok()))
            .unwrap_or_default()
    }

    async fn valid_activated_skills(&self, ctx: &dyn ReadonlyContext) -> Vec<LoadedSkill> {
        let mut valid = Vec::new();
        for activation in self.activated_skills(ctx) {
            let source = activation.source.as_deref().unwrap_or(&activation.name);
            let Ok(skill) = self.load_skill(ctx, source).await else {
                continue;
            };
            let document = skill.document();
            if document.id == activation.skill_id && document.hash == activation.hash {
                valid.push(skill);
            }
        }
        valid
    }

    /// Makes `skill` the newest active skill, and returns the names of those that made room
    /// for it.
    async fn activate(&self, ctx: &dyn ToolContext, skill: &LoadedSkill) -> Result<Vec<String>> {
        let document = skill.document();
        let limit = self.config.max_active_skills;
        if limit == 0 {
            return Err(AdkError::tool(format!(
                "cannot activate skill '{}': SkillToolsetConfig::max_active_skills is 0",
                document.name
            )));
        }
        let saved = self
            .valid_activated_skills(ctx)
            .await
            .into_iter()
            .map(|skill| ActivatedSkill {
                skill_id: skill.document().id.clone(),
                name: skill.document().name.clone(),
                hash: skill.document().hash.clone(),
                source: Some(skill.locator().to_string()),
            })
            .collect::<Vec<_>>();
        let scope = ActivationScope::of(ctx);
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let earlier = pending.iter().position(|entry| entry.run == scope);
        // The session does not hold this response's earlier loads yet; their list is complete.
        let mut active = earlier.map_or(saved, |earlier| pending[earlier].skills.clone());
        active.retain(|item| item.skill_id != document.id);
        active.push(ActivatedSkill {
            skill_id: document.id.clone(),
            name: document.name.clone(),
            hash: document.hash.clone(),
            source: Some(skill.locator().to_string()),
        });
        let excess = active.len().saturating_sub(limit);
        let deactivated = active.drain(..excess).map(|skill| skill.name).collect();

        let mut actions = ctx.actions();
        actions.state_delta.insert(
            scope.state_key.clone(),
            serde_json::to_value(&active)
                .map_err(|error| AdkError::tool(format!("serialize skill activation: {error}")))?,
        );
        ctx.set_actions(actions);
        match earlier {
            Some(earlier) => pending[earlier].skills = active,
            None => {
                if pending.len() >= MAX_PENDING_ACTIVATIONS {
                    pending.pop_front();
                }
                pending.push_back(PendingActivations { run: scope, skills: active });
            }
        }
        Ok(deactivated)
    }

    fn validate_skill_tools(&self, skill: &SkillDocument) -> Result<()> {
        if self.config.validation_mode != ValidationMode::Strict {
            return Ok(());
        }
        let missing = skill
            .allowed_tools
            .iter()
            .filter(|name| self.tool_registry.resolve(name).is_none())
            .cloned()
            .collect::<Vec<_>>();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(AdkError::tool(format!(
                "skill '{}' requires unavailable tools: {}",
                skill.name,
                missing.join(", ")
            )))
        }
    }

    fn resource_path(skill: &SkillDocument, requested: &str) -> Result<PathBuf> {
        let relative = Self::validate_resource_path(requested)?;
        let root = skill.path.parent().ok_or_else(|| {
            AdkError::tool(format!("skill '{}' has no parent resource directory", skill.name))
        })?;
        let root = fs::canonicalize(root)
            .map_err(|error| AdkError::tool(format!("resolve skill resource root: {error}")))?;
        let candidate = fs::canonicalize(root.join(relative)).map_err(|error| {
            AdkError::tool(format!("resource '{requested}' could not be resolved: {error}"))
        })?;
        if !candidate.starts_with(&root) {
            return Err(AdkError::tool("resource path escapes the skill directory"));
        }
        Ok(candidate)
    }

    fn validate_resource_path(requested: &str) -> Result<&Path> {
        let relative = Path::new(requested);
        // Check lexical components before filesystem resolution. Canonicalization
        // below then catches symlinks that would otherwise escape this package.
        if !matches!(
            relative.components().next(),
            Some(Component::Normal(prefix))
                if prefix == "references" || prefix == "assets" || prefix == "scripts"
        ) || relative.is_absolute()
            || relative.components().any(|component| matches!(component, Component::ParentDir))
        {
            return Err(AdkError::tool(
                "resource path must be a relative path under references/, assets/, or scripts/",
            ));
        }
        Ok(relative)
    }

    fn truncate(value: String, limit: usize) -> String {
        if value.chars().count() <= limit {
            return value;
        }
        let mut truncated = value.chars().take(limit).collect::<String>();
        truncated.push_str("\n[... truncated]");
        truncated
    }

    async fn resolve_business_tools(
        &self,
        ctx: &dyn ReadonlyContext,
    ) -> Result<Vec<Arc<dyn Tool>>> {
        let mut names = HashSet::new();
        let mut tools = Vec::new();
        let mut missing = Vec::new();

        for active in self.valid_activated_skills(ctx).await {
            for name in &active.document().allowed_tools {
                if !names.insert(name.clone()) {
                    continue;
                }
                match self.tool_registry.resolve(name) {
                    Some(tool) => tools.push(tool),
                    None => missing.push(name.clone()),
                }
            }
        }

        if !missing.is_empty() && self.config.validation_mode == ValidationMode::Strict {
            return Err(AdkError::tool(format!(
                "activated skills require unavailable tools: {}",
                missing.join(", ")
            )));
        }
        if !missing.is_empty() {
            tracing::warn!(missing_tools = ?missing, "omitting unavailable skill tools");
        }
        Ok(tools)
    }
}

#[async_trait]
impl Toolset for SkillToolset {
    fn name(&self) -> &str {
        "skills"
    }

    async fn tools(&self, ctx: Arc<dyn ReadonlyContext>) -> Result<Vec<Arc<dyn Tool>>> {
        // The session has the last response's activations when the next turn resolves tools.
        let scope = ActivationScope::of(ctx.as_ref());
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|entry| entry.run != scope);
        let mut tools = self.core_tools();
        #[cfg(feature = "vertex-skill-registry")]
        if let Some(client) = &self.registry_client {
            tools.push(Arc::new(SkillSearchTool::new(client.clone())));
        }
        tools.extend(self.resolve_business_tools(ctx.as_ref()).await?);
        Ok(tools)
    }

    async fn process_llm_request(
        &self,
        _ctx: Arc<dyn ReadonlyContext>,
        request: &mut LlmRequest,
    ) -> Result<()> {
        // LlmAgent instructions use user-role content for compatibility with
        // providers that do not support a system role. Keep this protocol in
        // the same request preamble, without persisting it to session history.
        let available_tools =
            [LIST_SKILLS_TOOL_NAME, LOAD_SKILL_TOOL_NAME, LOAD_SKILL_RESOURCE_TOOL_NAME];
        request.contents.insert(
            0,
            Content::new("user").with_text(build_skill_system_instruction(
                None,
                Some(&available_tools),
                None,
                false,
            )),
        );
        Ok(())
    }
}

struct ListSkillsTool {
    toolset: SkillToolset,
}

#[async_trait]
impl Tool for ListSkillsTool {
    fn name(&self) -> &str {
        "list_skills"
    }
    fn description(&self) -> &str {
        "Lists available skills with their names and descriptions."
    }
    fn is_read_only(&self) -> bool {
        true
    }
    fn is_concurrency_safe(&self) -> bool {
        true
    }
    fn parameters_schema(&self) -> Option<Value> {
        Some(json!({"type": "object", "properties": {}}))
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        serde_json::to_value(self.toolset.summaries())
            .map_err(|error| AdkError::tool(format!("serialize skill catalog: {error}")))
    }
}

struct LoadSkillTool {
    toolset: SkillToolset,
}

#[async_trait]
impl Tool for LoadSkillTool {
    fn name(&self) -> &str {
        "load_skill"
    }
    fn description(&self) -> &str {
        "Loads the SKILL.md instructions for a given skill."
    }
    fn parameters_schema(&self) -> Option<Value> {
        Some(
            json!({"type":"object","properties":{"skill_name":{"type":"string"}},"required":["skill_name"]}),
        )
    }
    async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
        let name = args
            .get("skill_name")
            .and_then(Value::as_str)
            .ok_or_else(|| AdkError::tool("missing required string argument 'skill_name'"))?;
        let skill = self.toolset.load_skill(ctx.as_ref(), name).await?;
        let document = skill.document();
        self.toolset.validate_skill_tools(document)?;
        let deactivated = self.toolset.activate(ctx.as_ref(), &skill).await?;
        let mut loaded = json!({
            "skillName": document.name,
            "skillId": document.id,
            "hash": document.hash,
            "instructions": SkillToolset::truncate(document.body.clone(), self.toolset.config.max_instruction_chars),
            "frontmatter": SkillSummary::from(document),
        });
        if !deactivated.is_empty() {
            loaded["notice"] = json!(format!(
                "At most {} skills are active at once. No longer active: {}. Load a skill again \
                 before you use its tools or resources.",
                self.toolset.config.max_active_skills,
                deactivated.join(", ")
            ));
            loaded["deactivatedSkills"] = json!(deactivated);
        }
        Ok(loaded)
    }
}

struct LoadSkillResourceTool {
    toolset: SkillToolset,
}

#[async_trait]
impl Tool for LoadSkillResourceTool {
    fn name(&self) -> &str {
        "load_skill_resource"
    }
    fn description(&self) -> &str {
        "Loads a resource file from references/, assets/, or scripts/ within a skill."
    }
    fn is_read_only(&self) -> bool {
        true
    }
    fn parameters_schema(&self) -> Option<Value> {
        Some(
            json!({"type":"object","properties":{"skill_name":{"type":"string"},"file_path":{"type":"string"}},"required":["skill_name","file_path"]}),
        )
    }
    async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
        let name = args
            .get("skill_name")
            .and_then(Value::as_str)
            .ok_or_else(|| AdkError::tool("missing required string argument 'skill_name'"))?;
        let path = args
            .get("file_path")
            .and_then(Value::as_str)
            .ok_or_else(|| AdkError::tool("missing required string argument 'file_path'"))?;
        let skill = self.toolset.load_skill(ctx.as_ref(), name).await?;
        let document = skill.document();
        if self.toolset.config.resource_access == ResourceAccessPolicy::ActivatedOnly
            && !self
                .toolset
                .valid_activated_skills(ctx.as_ref())
                .await
                .iter()
                .any(|item| item.document().id == document.id)
        {
            return Err(AdkError::tool(format!(
                "skill '{name}' must be loaded before reading its resources; call load_skill first"
            )));
        }
        let content = skill.resource_content(path)?;
        Ok(json!({
            "skillName": document.name,
            "filePath": path,
            "content": SkillToolset::truncate(content, self.toolset.config.max_resource_chars),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_core::{Artifacts, CallbackContext, Content, EventActions, MemoryEntry, State};
    use async_trait::async_trait;
    use std::{collections::HashMap, sync::Mutex};

    #[derive(Default)]
    struct TestState {
        values: HashMap<String, Value>,
    }

    impl State for TestState {
        fn get(&self, key: &str) -> Option<Value> {
            self.values.get(key).cloned()
        }

        fn set(&mut self, key: String, value: Value) {
            self.values.insert(key, value);
        }

        fn all(&self) -> HashMap<String, Value> {
            self.values.clone()
        }
    }

    struct TestContext {
        state: TestState,
        actions: Mutex<EventActions>,
        user_content: Content,
    }

    impl TestContext {
        fn new() -> Self {
            Self {
                state: TestState::default(),
                actions: Mutex::new(EventActions::default()),
                user_content: Content::new("user").with_text("test"),
            }
        }

        fn with_state(key: String, value: Value) -> Self {
            let mut state = TestState::default();
            state.set(key, value);
            Self {
                state,
                actions: Mutex::new(EventActions::default()),
                user_content: Content::new("user").with_text("test"),
            }
        }
    }

    #[async_trait]
    impl ReadonlyContext for TestContext {
        fn invocation_id(&self) -> &str {
            "invocation"
        }
        fn agent_name(&self) -> &str {
            "agent"
        }
        fn user_id(&self) -> &str {
            "user"
        }
        fn app_name(&self) -> &str {
            "app"
        }
        fn session_id(&self) -> &str {
            "session"
        }
        fn branch(&self) -> &str {
            ""
        }
        fn user_content(&self) -> &Content {
            &self.user_content
        }
        fn state(&self) -> Option<&dyn State> {
            Some(&self.state)
        }
    }

    #[async_trait]
    impl CallbackContext for TestContext {
        fn artifacts(&self) -> Option<Arc<dyn Artifacts>> {
            None
        }
    }

    #[async_trait]
    impl ToolContext for TestContext {
        fn function_call_id(&self) -> &str {
            "call"
        }
        fn actions(&self) -> EventActions {
            self.actions.lock().expect("actions lock").clone()
        }
        fn set_actions(&self, actions: EventActions) {
            *self.actions.lock().expect("actions lock") = actions;
        }
        async fn search_memory(&self, _query: &str) -> Result<Vec<MemoryEntry>> {
            Ok(Vec::new())
        }
    }

    struct DummyTool;

    #[async_trait]
    impl Tool for DummyTool {
        fn name(&self) -> &str {
            "weather_lookup"
        }
        fn description(&self) -> &str {
            "Looks up weather."
        }
        async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
            Ok(Value::Null)
        }
    }

    struct TestRegistry;

    impl ToolRegistry for TestRegistry {
        fn resolve(&self, tool_name: &str) -> Option<Arc<dyn Tool>> {
            (tool_name == "weather_lookup").then(|| Arc::new(DummyTool) as Arc<dyn Tool>)
        }
    }

    fn setup() -> (tempfile::TempDir, SkillToolset) {
        let temp = tempfile::tempdir().expect("tempdir");
        let skill_dir = temp.path().join(".skills/weather");
        fs::create_dir_all(skill_dir.join("references")).expect("skill directories");
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: weather\ndescription: Answer weather questions\nallowed-tools: [weather_lookup]\n---\nLoad references/units.md before answering.\n",
        )
        .expect("skill file");
        fs::write(skill_dir.join("references/units.md"), "Use Celsius.").expect("reference");
        let index = Arc::new(crate::load_skill_index(temp.path()).expect("skill index"));
        (temp, SkillToolset::new(index, Arc::new(TestRegistry), SkillToolsetConfig::default()))
    }

    fn tool_by_name(tools: &[Arc<dyn Tool>], name: &str) -> Arc<dyn Tool> {
        tools.iter().find(|tool| tool.name() == name).expect("tool present").clone()
    }

    #[test]
    fn skill_system_instruction_reflects_available_tools() {
        let default_instruction = build_skill_system_instruction(None, None, None, false);
        assert_eq!(&*DEFAULT_SKILL_SYSTEM_INSTRUCTION, &default_instruction);
        assert!(default_instruction.contains("`load_skill`"));
        assert!(default_instruction.contains("You cannot run them"));
        assert!(default_instruction.contains("must be loaded first"));
        assert!(default_instruction.contains("then retry the resource request once"));

        let filtered = build_skill_system_instruction(
            Some("workspace"),
            Some(&[LIST_SKILLS_TOOL_NAME, LOAD_SKILL_TOOL_NAME]),
            None,
            false,
        );
        assert!(filtered.contains("`workspace_load_skill`"));
        assert!(!filtered.contains("The `workspace_load_skill_resource` tool is for viewing"));
        assert!(!filtered.contains("If `workspace_load_skill_resource` returns any error"));
        assert!(filtered.contains("The following tools are NOT available"));
    }

    #[tokio::test]
    async fn loading_a_skill_activates_its_declared_tool_and_resource_access() {
        let (_temp, toolset) = setup();
        let first_context = Arc::new(TestContext::new());
        let initial_tools = toolset.tools(first_context.clone()).await.expect("initial tools");
        assert_eq!(initial_tools.len(), 3);
        assert!(!initial_tools.iter().any(|tool| tool.name() == "weather_lookup"));

        let load = tool_by_name(&initial_tools, "load_skill");
        let loaded = load
            .execute(first_context.clone(), json!({"skill_name": "weather"}))
            .await
            .expect("load skill");
        assert_eq!(loaded["skillName"], "weather");
        assert!(loaded["instructions"].as_str().expect("instructions").contains("units.md"));

        let state_key = SkillToolset::activation_state_key("agent");
        let activation =
            first_context.actions().state_delta.remove(&state_key).expect("activation state");
        let second_context = Arc::new(TestContext::with_state(state_key, activation));
        let activated_tools = toolset.tools(second_context.clone()).await.expect("activated tools");
        assert!(activated_tools.iter().any(|tool| tool.name() == "weather_lookup"));

        let resource = tool_by_name(&activated_tools, "load_skill_resource");
        let loaded_resource = resource
            .execute(
                second_context,
                json!({"skill_name": "weather", "file_path": "references/units.md"}),
            )
            .await
            .expect("load resource");
        assert_eq!(loaded_resource["content"], "Use Celsius.");
    }

    #[tokio::test]
    async fn default_resources_require_activation() {
        let (_temp, toolset) = setup();
        let context = Arc::new(TestContext::new());
        let resource = tool_by_name(
            &toolset.tools(context.clone()).await.expect("tools"),
            "load_skill_resource",
        );
        let error = resource
            .execute(context, json!({"skill_name": "weather", "file_path": "references/units.md"}))
            .await
            .expect_err("resource access must require activation by default");
        assert!(error.to_string().contains("must be loaded"));
    }

    #[tokio::test]
    async fn google_compatible_policy_allows_direct_resource_reads() {
        let (_temp, mut toolset) = setup();
        toolset.config.resource_access = ResourceAccessPolicy::GoogleCompatible;
        let context = Arc::new(TestContext::new());
        let resource = tool_by_name(
            &toolset.tools(context.clone()).await.expect("tools"),
            "load_skill_resource",
        );
        let loaded = resource
            .execute(context, json!({"skill_name": "weather", "file_path": "references/units.md"}))
            .await
            .expect("explicit Google-compatible resource read");
        assert_eq!(loaded["content"], "Use Celsius.");
    }

    #[tokio::test]
    async fn resources_require_activation_and_reject_path_traversal() {
        let (_temp, mut toolset) = setup();
        toolset.config.resource_access = ResourceAccessPolicy::ActivatedOnly;
        let context = Arc::new(TestContext::new());
        let tools = toolset.tools(context.clone()).await.expect("tools");
        let resource = tool_by_name(&tools, "load_skill_resource");
        let error = resource
            .execute(
                context.clone(),
                json!({"skill_name": "weather", "file_path": "references/units.md"}),
            )
            .await
            .expect_err("activation denial must remain a tool error");
        assert!(error.to_string().contains("call load_skill first"));

        let load = tool_by_name(&tools, "load_skill");
        load.execute(context.clone(), json!({"skill_name": "weather"})).await.expect("load skill");
        let state_key = SkillToolset::activation_state_key("agent");
        let activation =
            context.actions().state_delta.remove(&state_key).expect("activation state");
        let active_context = Arc::new(TestContext::with_state(state_key, activation));
        let error = resource
            .execute(
                active_context,
                json!({"skill_name": "weather", "file_path": "references/../SKILL.md"}),
            )
            .await
            .expect_err("traversal must fail");
        assert!(error.to_string().contains("resource path"));
    }

    /// A registry endpoint on 127.0.0.1 that records every request path and answers 404.
    #[cfg(feature = "vertex-skill-registry")]
    async fn recording_registry() -> (Arc<SkillRegistryClient>, Arc<Mutex<Vec<String>>>) {
        use crate::registry::SkillRegistryConfig;
        let paths: Arc<Mutex<Vec<String>>> = Arc::default();
        let recorded = paths.clone();
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            let recorded = recorded.clone();
            async move {
                recorded.lock().expect("paths lock").push(uri.path().to_string());
                axum::http::StatusCode::NOT_FOUND
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let endpoint = format!("http://{}", listener.local_addr().expect("address"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let config = SkillRegistryConfig::new("own", "us-central1").with_endpoint(endpoint);
        let credentials =
            google_cloud_auth::credentials::api_key_credentials::Builder::new("k").build();
        let client = SkillRegistryClient::with_credentials(config, credentials).expect("client");
        (Arc::new(client), paths)
    }

    #[cfg(feature = "vertex-skill-registry")]
    #[tokio::test]
    async fn model_supplied_names_reach_only_this_projects_registry_skills() {
        let (client, paths) = recording_registry().await;
        let toolset = SkillToolset::new(
            Arc::new(SkillIndex::new(Vec::new())),
            Arc::new(TestRegistry),
            SkillToolsetConfig::default(),
        )
        .with_registry_client(client);
        let context = Arc::new(TestContext::new());
        let load =
            tool_by_name(&toolset.tools(context.clone()).await.expect("tools"), "load_skill");

        for hostile in [
            "projects/victim/locations/us-central1/skills/payroll",
            "../../victim/locations/us-central1/skills/payroll",
            "projects/own/locations/us-central1/skills/../../../victim/skills/payroll",
            "payroll?alt=media",
            "Payroll",
        ] {
            let error = load
                .execute(context.clone(), json!({ "skill_name": hostile }))
                .await
                .expect_err(hostile);
            assert!(error.message.contains("was not found"), "{hostile}: {}", error.message);
        }
        assert_eq!(*paths.lock().expect("paths lock"), Vec::<String>::new());

        for own in ["expense-report", "projects/own/locations/us-central1/skills/expense-report"] {
            let _ = load.execute(context.clone(), json!({ "skill_name": own })).await;
        }
        assert_eq!(
            *paths.lock().expect("paths lock"),
            vec![
                "/v1beta1/projects/own/locations/us-central1/skills/expense-report".to_string();
                2
            ]
        );
    }
}

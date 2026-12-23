//! Skills loaded through `SkillToolset` stay active together: the next skill keeps the tools
//! of the one before it, one past `max_active_skills` takes the oldest one's place, and an agent
//! that a workflow or a team runs has the skills it loaded and no other agent's.
#![cfg(feature = "skills-progressive-disclosure")]

use adk_agent::{
    BlackboardPolicy, BlackboardSchedule, BlackboardSpec, LlmAgentBuilder, LoopAgent,
    ParallelAgent, RelationshipKind, SequentialAgent, TeamMemberSpec, TeamRelationship, TeamSpec,
};
use adk_core::{
    Agent, Content, FinishReason, Llm, LlmRequest, LlmResponse, LlmResponseStream, Part, Result,
    Tool, ToolContext, ToolExecutionStrategy, ToolRegistry,
};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use adk_skill::{SkillToolset, SkillToolsetConfig, load_skill_index};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Answers each request with the next scripted reply and keeps the requests.
struct ScriptedModel {
    requests: Mutex<Vec<LlmRequest>>,
    replies: Mutex<VecDeque<Content>>,
}

impl ScriptedModel {
    fn new(replies: Vec<Content>) -> Arc<Self> {
        Arc::new(Self { requests: Mutex::default(), replies: Mutex::new(replies.into()) })
    }

    /// The skill tools each request declared, sorted.
    fn skill_tools(&self) -> Vec<Vec<String>> {
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .map(|request| {
                let mut names: Vec<String> =
                    request.tools.keys().filter(|name| name.ends_with("_tool")).cloned().collect();
                names.sort();
                names
            })
            .collect()
    }

    /// The requests that carry a failed tool call.
    fn failures(&self) -> usize {
        let requests = self.requests.lock().unwrap();
        let text = |request: &LlmRequest| serde_json::to_string(&request.contents).unwrap();
        requests.iter().filter(|request| text(request).contains("failed")).count()
    }

    /// The last request as JSON text.
    fn last_request(&self) -> String {
        let requests = self.requests.lock().unwrap();
        serde_json::to_string(&requests.last().unwrap().contents).unwrap()
    }
}

#[async_trait]
impl Llm for ScriptedModel {
    fn name(&self) -> &str {
        "scripted"
    }

    async fn generate_content(
        &self,
        request: LlmRequest,
        _stream: bool,
    ) -> Result<LlmResponseStream> {
        self.requests.lock().unwrap().push(request);
        let reply = self.replies.lock().unwrap().pop_front();
        let response = LlmResponse {
            content: Some(reply.unwrap_or_else(|| Content::new("model").with_text("done"))),
            finish_reason: Some(FinishReason::Stop),
            turn_complete: true,
            ..LlmResponse::default()
        };
        Ok(Box::pin(futures::stream::iter([Ok(response)])))
    }
}

/// One model response that loads each of `skills`.
fn load(skills: &[&str]) -> Content {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    Content {
        role: "model".to_string(),
        parts: skills
            .iter()
            .map(|skill| Part::FunctionCall {
                name: "load_skill".to_string(),
                args: json!({ "skill_name": skill }),
                id: Some(format!("load-{}", CALLS.fetch_add(1, Ordering::Relaxed))),
                thought_signature: None,
            })
            .collect(),
    }
}

struct NamedTool(String);

#[async_trait]
impl Tool for NamedTool {
    fn name(&self) -> &str {
        &self.0
    }
    fn description(&self) -> &str {
        "A skill's tool"
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        Ok(json!("ok"))
    }
}

struct AnyTool;

impl ToolRegistry for AnyTool {
    fn resolve(&self, name: &str) -> Option<Arc<dyn Tool>> {
        Some(Arc::new(NamedTool(name.to_string())))
    }
}

/// A toolset over the skills `alpha`, `beta` and `gamma`, each with a tool and a resource.
fn skills(max_active_skills: usize) -> (tempfile::TempDir, Arc<SkillToolset>) {
    let root = tempfile::tempdir().unwrap();
    for skill in ["alpha", "beta", "gamma"] {
        let dir = root.path().join(".skills").join(skill);
        std::fs::create_dir_all(dir.join("references")).unwrap();
        std::fs::write(dir.join("references/guide.md"), format!("the {skill} guide")).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!(
                "---\nname: {skill}\ndescription: Does {skill}\nallowed-tools: [{skill}_tool]\n\
                 ---\nUse {skill}_tool.\n"
            ),
        )
        .unwrap();
    }
    let config = SkillToolsetConfig { max_active_skills, ..SkillToolsetConfig::default() };
    let index = Arc::new(load_skill_index(root.path()).unwrap());
    (root, Arc::new(SkillToolset::new(index, Arc::new(AnyTool), config)))
}

fn agent(name: &str, model: &Arc<ScriptedModel>, toolset: &Arc<SkillToolset>) -> Arc<dyn Agent> {
    Arc::new(
        LlmAgentBuilder::new(name)
            .description("uses skills")
            .model(model.clone())
            .toolset(toolset.clone())
            .build()
            .unwrap(),
    )
}

async fn run(root: Arc<dyn Agent>) {
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "app".to_string(),
            user_id: "user".to_string(),
            session_id: Some("session".to_string()),
            state: HashMap::new(),
        })
        .await
        .unwrap();
    let runner =
        Runner::builder().app_name("app").agent(root).session_service(sessions).build().unwrap();
    let events = runner
        .run_str("user", "session", Content::new("user").with_text("go"))
        .await
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    assert!(events.iter().all(std::result::Result::is_ok), "{events:?}");
}

#[tokio::test]
async fn each_loaded_skill_keeps_the_tools_of_the_earlier_ones() {
    let (_root, toolset) = skills(8);
    let model = ScriptedModel::new(vec![load(&["alpha"]), load(&["beta"]), load(&["gamma"])]);

    run(agent("solo", &model, &toolset)).await;

    assert_eq!(
        model.skill_tools(),
        [
            vec![],
            vec!["alpha_tool"],
            vec!["alpha_tool", "beta_tool"],
            vec!["alpha_tool", "beta_tool", "gamma_tool"],
        ]
    );
}

#[tokio::test]
async fn skills_loaded_in_one_response_are_all_active() {
    for strategy in [ToolExecutionStrategy::Sequential, ToolExecutionStrategy::Parallel] {
        let (_root, toolset) = skills(8);
        let model = ScriptedModel::new(vec![load(&["alpha", "beta", "gamma"])]);
        let agent = LlmAgentBuilder::new("solo")
            .model(model.clone())
            .toolset(toolset)
            .tool_execution_strategy(strategy)
            .build()
            .unwrap();

        run(Arc::new(agent)).await;

        assert_eq!(
            model.skill_tools(),
            [vec![], vec!["alpha_tool", "beta_tool", "gamma_tool"]],
            "{strategy:?}"
        );
    }
}

#[tokio::test]
async fn a_skill_past_the_limit_takes_the_oldest_ones_place() {
    for turns in [
        vec![load(&["alpha"]), load(&["beta"]), load(&["gamma"])],
        vec![load(&["alpha", "beta", "gamma"])],
        vec![load(&["alpha", "beta"]), load(&["gamma"])],
    ] {
        let (_root, toolset) = skills(2);
        let model = ScriptedModel::new(turns);

        run(agent("solo", &model, &toolset)).await;

        assert_eq!(model.skill_tools().last().unwrap(), &["beta_tool", "gamma_tool"]);
        // The model learns which skill it no longer has.
        let last = model.last_request();
        assert!(last.contains(r#""deactivatedSkills":["alpha"]"#), "{last}");
        assert_eq!(model.failures(), 0, "{last}");
    }
}

#[tokio::test]
async fn loading_an_active_skill_again_makes_it_the_newest() {
    for turns in [
        vec![load(&["alpha"]), load(&["beta"]), load(&["alpha"]), load(&["gamma"])],
        vec![load(&["alpha", "beta", "alpha", "gamma"])],
    ] {
        let (_root, toolset) = skills(2);
        let model = ScriptedModel::new(turns);

        run(agent("solo", &model, &toolset)).await;

        assert_eq!(model.skill_tools().last().unwrap(), &["alpha_tool", "gamma_tool"]);
        assert!(model.last_request().contains(r#""deactivatedSkills":["beta"]"#));
    }
}

/// The limit never ends a session's use of skills, however many it loads.
#[tokio::test]
async fn a_long_session_keeps_loading_skills() {
    let (_root, toolset) = skills(2);
    let turns = ["alpha", "beta", "gamma"].iter().cycle().take(20).map(|skill| load(&[skill]));
    let model = ScriptedModel::new(turns.collect());

    run(agent("solo", &model, &toolset)).await;

    assert_eq!(model.skill_tools().last().unwrap(), &["alpha_tool", "beta_tool"]);
    assert_eq!(model.failures(), 0);
}

#[tokio::test]
async fn a_loaded_skill_opens_its_resources() {
    let (_root, toolset) = skills(8);
    let read = Content {
        role: "model".to_string(),
        parts: vec![Part::FunctionCall {
            name: "load_skill_resource".to_string(),
            args: json!({ "skill_name": "alpha", "file_path": "references/guide.md" }),
            id: Some("read-guide".to_string()),
            thought_signature: None,
        }],
    };
    let model = ScriptedModel::new(vec![load(&["alpha"]), read]);

    run(agent("solo", &model, &toolset)).await;

    let last = model.last_request();
    assert!(last.contains("the alpha guide"), "{last}");
}

#[tokio::test]
async fn an_agent_run_by_another_keeps_the_skills_it_loaded() {
    let team = |agent: Arc<dyn Agent>| -> Arc<dyn Agent> {
        let helper = LlmAgentBuilder::new("helper").model(ScriptedModel::new(Vec::new()));
        let spec = TeamSpec {
            name: "team".into(),
            description: "uses skills".into(),
            coordinator: "worker".into(),
            members: vec![TeamMemberSpec::new("worker"), TeamMemberSpec::new("helper")],
            relationships: vec![TeamRelationship::new(
                "worker",
                "helper",
                RelationshipKind::Handoff,
            )],
            policy: Default::default(),
        };
        Arc::new(spec.compile(vec![agent, Arc::new(helper.build().unwrap())]).unwrap())
    };
    let blackboard = |agent: Arc<dyn Agent>| -> Arc<dyn Agent> {
        let spec = BlackboardSpec {
            name: "board".into(),
            description: String::new(),
            members: vec!["worker".into()],
            schedule: BlackboardSchedule::RoundRobin,
            transitions: Vec::new(),
            policy: BlackboardPolicy { max_rounds: 1, ..BlackboardPolicy::default() },
        };
        Arc::new(spec.compile(vec![agent]).unwrap())
    };
    type Wrap<'a> = &'a dyn Fn(Arc<dyn Agent>) -> Arc<dyn Agent>;
    let shapes: [(&str, Wrap); 5] = [
        ("sequential", &|agent| Arc::new(SequentialAgent::new("flow", vec![agent]))),
        ("parallel", &|agent| Arc::new(ParallelAgent::new("flow", vec![agent]))),
        ("loop", &|agent| Arc::new(LoopAgent::new("flow", vec![agent]).with_max_iterations(1))),
        ("team", &team),
        ("blackboard", &blackboard),
    ];
    for (shape, wrap) in shapes {
        let (_root, toolset) = skills(8);
        let model = ScriptedModel::new(vec![load(&["alpha"]), load(&["beta"])]);

        run(wrap(agent("worker", &model, &toolset))).await;

        assert_eq!(
            model.skill_tools(),
            [vec![], vec!["alpha_tool"], vec!["alpha_tool", "beta_tool"]],
            "{shape}"
        );
    }
}

#[tokio::test]
async fn sibling_agents_do_not_share_loaded_skills() {
    let (_root, toolset) = skills(8);
    let first = ScriptedModel::new(vec![load(&["alpha"]), load(&["gamma"])]);
    let second = ScriptedModel::new(vec![load(&["beta"])]);
    let flow = ParallelAgent::new(
        "flow",
        vec![agent("first", &first, &toolset), agent("second", &second, &toolset)],
    );

    run(Arc::new(flow)).await;

    assert_eq!(first.skill_tools().last().unwrap(), &["alpha_tool", "gamma_tool"]);
    assert_eq!(second.skill_tools().last().unwrap(), &["beta_tool"]);
}

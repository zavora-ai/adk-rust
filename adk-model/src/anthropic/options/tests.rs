use adk_core::{
    CachePolicy, CacheTtl, Content, Effort, EffortLevel, EffortPolicy, EndUser,
    GenerateContentConfig, LlmRequest, RequestOptions, ServiceTier, ToolChoice,
};
use serde_json::{Value, json};

use super::super::client::AnthropicClient;
use super::super::config::AnthropicConfig;

fn request(options: RequestOptions) -> LlmRequest {
    let mut request = LlmRequest {
        model: String::new(),
        contents: vec![Content::new("user").with_text("weather?")],
        tools: adk_core::ToolDeclarations::new(),
        config: None,
        previous_response_id: None,
    };
    options.apply_to_request(&mut request);
    request
}

fn with_tool(mut request: LlmRequest) -> LlmRequest {
    request.tools.insert(
        "get_weather".to_string(),
        json!({"description": "Weather", "parameters": {"type": "object", "properties": {}}}),
    );
    request
}

fn body_with(model: &str, request: &LlmRequest, config: &AnthropicConfig) -> Value {
    let params = AnthropicClient::build_message_params(model, 4096, request, config)
        .expect("request should build");
    serde_json::to_value(params).expect("parameters serialize")
}

fn body(model: &str, request: &LlmRequest) -> Value {
    body_with(model, request, &AnthropicConfig::new("test", model))
}

fn refusal(model: &str, request: &LlmRequest) -> adk_core::AdkError {
    AnthropicClient::build_message_params(
        model,
        4096,
        request,
        &AnthropicConfig::new("test", model),
    )
    .expect_err("request should be refused")
}

#[test]
fn request_effort_xhigh_and_max_reach_output_config_over_the_config_effort() {
    for (level, wire) in [(EffortLevel::XHigh, "xhigh"), (EffortLevel::Max, "max")] {
        let mut request = request(RequestOptions::new().with_effort(level));
        request.config.as_mut().unwrap().effort = Some(Effort::Low);
        let body = body("claude-opus-5-5", &request);
        assert_eq!(body["output_config"]["effort"], json!(wire), "{wire}");
        // Deep effort brings the automatic task budget, as a configured one does.
        assert_eq!(body["output_config"]["task_budget"]["type"], json!("tokens"), "{wire}");
        assert_eq!(body["thinking"], json!({"type": "adaptive"}), "{wire}");
    }
}

#[test]
fn request_effort_raises_the_default_cap_like_the_config_effort() {
    let request = request(RequestOptions::new().with_effort(EffortLevel::Max));
    let body = body("claude-opus-5-5", &request);
    assert_eq!(
        body["max_tokens"],
        json!(crate::catalog::anthropic_deep_effort_max_tokens("claude-opus-5-5"))
    );
}

#[test]
fn request_effort_outside_the_row_is_clamped_or_refused() {
    let clamped = request(RequestOptions::new().with_effort(EffortLevel::None));
    assert_eq!(body("claude-sonnet-5-5", &clamped)["output_config"], json!({"effort": "low"}));

    let refused = request(
        RequestOptions::new()
            .with_effort(EffortLevel::Minimal)
            .with_effort_policy(EffortPolicy::Refuse),
    );
    assert_eq!(refusal("claude-sonnet-5-5", &refused).code, super::EFFORT_UNSUPPORTED);
    // A model without a row takes `low` to `max` and clamps the rest the same way.
    assert_eq!(refusal("claude-opus-4-6", &refused).code, super::EFFORT_UNSUPPORTED);
    let clamped = request(RequestOptions::new().with_effort(EffortLevel::Minimal));
    assert_eq!(body("claude-opus-4-6", &clamped)["output_config"], json!({"effort": "low"}));
}

#[test]
fn request_effort_on_a_model_without_effort_control_is_refused_only_under_refuse() {
    let refused = request(
        RequestOptions::new()
            .with_effort(EffortLevel::High)
            .with_effort_policy(EffortPolicy::Refuse),
    );
    assert_eq!(refusal("claude-haiku-4-5", &refused).code, super::EFFORT_UNSUPPORTED);
    let ignored = request(RequestOptions::new().with_effort(EffortLevel::High));
    assert_eq!(body("claude-haiku-4-5", &ignored).get("output_config"), None);
}

#[test]
fn end_user_reaches_metadata_user_id() {
    let user = EndUser::hashed(b"salt", "ana@example.com");
    let request = request(RequestOptions::new().with_end_user(user.clone()));
    assert_eq!(body("claude-sonnet-5-5", &request)["metadata"], json!({"user_id": user.id}));
}

#[test]
fn cache_ttl_turns_on_caching_at_that_ttl_over_the_client_ttl() {
    let mut request =
        request(RequestOptions::new().with_cache(CachePolicy::new().with_ttl(CacheTtl::Long)));
    request.contents.insert(0, Content::new("system").with_text("Be brief."));
    let config = AnthropicConfig::new("test", "claude-sonnet-5-5")
        .with_prompt_caching(false)
        .with_prompt_cache_ttl(adk_anthropic::CacheTtl::five_minutes());
    let body = body_with("claude-sonnet-5-5", &request, &config);
    let long = json!({"type": "ephemeral", "ttl": "1h"});
    assert_eq!(body["cache_control"], long);
    assert_eq!(
        body["system"],
        json!([{"type": "text", "text": "Be brief.", "cache_control": long}])
    );

    let short = self::request(
        RequestOptions::new().with_cache(CachePolicy::new().with_ttl(CacheTtl::Short)),
    );
    assert_eq!(
        self::body("claude-sonnet-5-5", &short)["cache_control"],
        json!({"type": "ephemeral", "ttl": "5m"})
    );
}

#[test]
fn cache_breakpoints_mark_the_message_or_system_prompt_of_the_content() {
    let mut request = request(
        RequestOptions::new().with_cache(CachePolicy::new().with_breakpoint(0).with_breakpoint(1)),
    );
    request.contents = vec![
        Content::new("system").with_text("Be brief."),
        Content::new("user").with_text("first"),
        Content::new("model").with_text("answer"),
        Content::new("user").with_text("second"),
    ];
    let uncached = AnthropicConfig::new("test", "claude-sonnet-4-6").with_prompt_caching(false);
    let body = body_with("claude-sonnet-4-6", &request, &uncached);
    let mark = json!({"type": "ephemeral"});
    assert_eq!(
        body["system"],
        json!([{"type": "text", "text": "Be brief.", "cache_control": mark}])
    );
    assert_eq!(
        body["messages"][0]["content"],
        json!([{"type": "text", "text": "first", "cache_control": mark}])
    );
    assert_eq!(body["messages"][1]["content"], json!([{"type": "text", "text": "answer"}]));
    assert!(!body["messages"][2].to_string().contains("cache_control"));
    // Breakpoints alone turn on no automatic caching.
    assert_eq!(body.get("cache_control"), None);
}

#[test]
fn a_cache_breakpoint_past_the_contents_is_refused() {
    let request = request(RequestOptions::new().with_cache(CachePolicy::new().with_breakpoint(3)));
    assert_eq!(refusal("claude-sonnet-5-5", &request).code, super::INVALID_CACHE_BREAKPOINT);
}

#[test]
fn cache_key_and_diagnostics_change_nothing_on_the_wire() {
    let plain = body("claude-sonnet-5-5", &request(RequestOptions::new()));
    let hinted = request(
        RequestOptions::new()
            .with_cache(CachePolicy::new().with_key("tenant-7").with_diagnostics()),
    );
    assert_eq!(body("claude-sonnet-5-5", &hinted), plain);
}

#[test]
fn priority_tier_sends_fast_speed_and_standard_overrides_the_config() {
    let priority = request(RequestOptions::new().with_service_tier(ServiceTier::Priority));
    assert_eq!(body("claude-opus-5-5", &priority)["speed"], json!("fast"));

    let standard = request(RequestOptions::new().with_service_tier(ServiceTier::Standard));
    let fast = AnthropicConfig::new("test", "claude-opus-5-5").with_fast_mode(true);
    assert_eq!(body_with("claude-opus-5-5", &standard, &fast).get("speed"), None);
    let auto = request(RequestOptions::new().with_service_tier(ServiceTier::Auto));
    assert_eq!(body_with("claude-opus-5-5", &auto, &fast)["speed"], json!("fast"));
}

#[test]
fn tiers_the_messages_api_does_not_serve_are_refused() {
    let priority = request(RequestOptions::new().with_service_tier(ServiceTier::Priority));
    assert_eq!(refusal("claude-sonnet-5-5", &priority).code, super::SERVICE_TIER_UNSUPPORTED);
    for tier in [ServiceTier::Batch, ServiceTier::Flex, ServiceTier::Ultrafast, ServiceTier::Scale]
    {
        let request = request(RequestOptions::new().with_service_tier(tier));
        assert_eq!(
            refusal("claude-opus-5-5", &request).code,
            super::SERVICE_TIER_UNSUPPORTED,
            "{tier:?}"
        );
    }
}

#[test]
fn required_tool_choice_sends_any_where_the_model_takes_it() {
    let request = with_tool(request(RequestOptions::new().with_tool_choice(ToolChoice::Required)));
    assert_eq!(body("claude-haiku-5-5", &request)["tool_choice"], json!({"type": "any"}));
}

#[test]
fn required_tool_choice_is_refused_where_a_forced_choice_returns_400() {
    let request = with_tool(request(RequestOptions::new().with_tool_choice(ToolChoice::Required)));
    for model in ["claude-opus-5-5", "claude-sonnet-5-5", "claude-fable-5-2", "claude-fable-5-1"] {
        assert_eq!(refusal(model, &request).code, super::TOOL_CHOICE_UNSUPPORTED, "{model}");
    }
    let toolless = self::request(RequestOptions::new().with_tool_choice(ToolChoice::Required));
    assert_eq!(refusal("claude-haiku-5-5", &toolless).code, super::TOOL_CHOICE_UNSUPPORTED);
}

#[test]
fn none_and_an_empty_only_send_tool_choice_none() {
    for choice in [ToolChoice::None, ToolChoice::Only(Vec::new())] {
        let request = with_tool(request(RequestOptions::new().with_tool_choice(choice.clone())));
        assert_eq!(
            body("claude-sonnet-5-5", &request)["tool_choice"],
            json!({"type": "none"}),
            "{choice:?}"
        );
    }
}

#[test]
fn only_with_names_is_refused() {
    let request = with_tool(request(
        RequestOptions::new().with_tool_choice(ToolChoice::Only(vec!["get_weather".into()])),
    ));
    assert_eq!(refusal("claude-haiku-5-5", &request).code, super::TOOL_CHOICE_UNSUPPORTED);
}

#[test]
fn auto_tool_choice_sends_the_api_default() {
    let request = with_tool(request(RequestOptions::new().with_tool_choice(ToolChoice::Auto)));
    assert_eq!(body("claude-sonnet-5-5", &request).get("tool_choice"), None);
}

#[test]
fn a_request_without_options_keeps_the_config_effort() {
    let mut request = request(RequestOptions::new());
    request.config =
        Some(GenerateContentConfig { effort: Some(Effort::High), ..Default::default() });
    assert_eq!(body("claude-opus-5-5", &request)["output_config"], json!({"effort": "high"}));
}

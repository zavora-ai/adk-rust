//! Wire-format and behavior tests for the Interactions API types.
//!
//! These tests validate (de)serialization against the documented Gemini
//! Interactions API schema (steps schema, `Api-Revision: 2026-05-20`). They run
//! with `--features interactions` and require no network access.

#![cfg(feature = "interactions")]

use adk_gemini::interactions::{
    Content, CreateInteractionRequest, Input, Interaction, InteractionSseEvent, InteractionStatus,
    ResponseFormat, Step, StepDelta, Tool,
};
use serde_json::json;

#[test]
fn parses_simple_model_output_response() {
    let body = json!({
        "id": "v1_abc",
        "model": "gemini-3.5-flash",
        "object": "interaction",
        "status": "completed",
        "steps": [
            { "type": "model_output", "content": [{ "type": "text", "text": "Hello there." }] }
        ],
        "usage": {
            "total_input_tokens": 7,
            "total_output_tokens": 20,
            "total_thought_tokens": 22,
            "total_tokens": 49
        }
    });

    let interaction: Interaction = serde_json::from_value(body).unwrap();
    assert_eq!(interaction.id, "v1_abc");
    assert_eq!(interaction.status, InteractionStatus::Completed);
    assert!(interaction.status.is_terminal());
    assert_eq!(interaction.output_text().as_deref(), Some("Hello there."));
    assert_eq!(interaction.usage.unwrap().total_tokens, 49);
}

#[test]
fn output_text_returns_last_model_output() {
    // Interleaved thought + model_output: output_text should skip the thought
    // and return the final model_output text.
    let body = json!({
        "id": "v1_x",
        "status": "completed",
        "steps": [
            { "type": "thought", "summary": [{ "type": "text", "text": "thinking..." }] },
            { "type": "model_output", "content": [{ "type": "text", "text": "The answer is 42." }] }
        ]
    });
    let interaction: Interaction = serde_json::from_value(body).unwrap();
    assert_eq!(interaction.output_text().as_deref(), Some("The answer is 42."));
}

#[test]
fn parses_function_call_requires_action() {
    let body = json!({
        "id": "v1_fc",
        "status": "requires_action",
        "steps": [
            {
                "type": "function_call",
                "id": "gth23981",
                "name": "get_weather",
                "arguments": { "location": "Boston, MA" }
            }
        ]
    });

    let interaction: Interaction = serde_json::from_value(body).unwrap();
    assert!(interaction.status.requires_action());
    let pending = interaction.pending_function_calls();
    assert_eq!(pending.len(), 1);
    let (id, name, args) = &pending[0];
    assert_eq!(id, "gth23981");
    assert_eq!(name, "get_weather");
    assert_eq!(args["location"], json!("Boston, MA"));
    // A requires_action interaction has no final text output.
    assert_eq!(interaction.output_text(), None);
}

#[test]
fn server_side_tool_steps_round_trip_as_other() {
    // Server-side tool steps we don't model explicitly must survive as Step::Other.
    let body = json!({
        "id": "v1_search",
        "status": "completed",
        "steps": [
            { "type": "google_search_call", "id": "search_1", "arguments": { "queries": ["x"] } },
            { "type": "model_output", "content": [{ "type": "text", "text": "done" }] }
        ]
    });
    let interaction: Interaction = serde_json::from_value(body).unwrap();
    assert_eq!(interaction.steps.len(), 2);
    assert!(matches!(interaction.steps[0], Step::Other(_)));
    assert_eq!(interaction.output_text().as_deref(), Some("done"));
}

#[test]
fn request_serializes_with_bare_text_input() {
    let req = CreateInteractionRequest {
        model: Some("gemini-3.5-flash".to_string()),
        input: Input::Text("Hello".to_string()),
        ..Default::default()
    };
    let value = serde_json::to_value(&req).unwrap();
    assert_eq!(value["model"], json!("gemini-3.5-flash"));
    assert_eq!(value["input"], json!("Hello"));
    // Optional/empty fields are omitted.
    assert!(value.get("tools").is_none());
    assert!(value.get("agent").is_none());
    assert!(value.get("stream").is_none());
}

#[test]
fn request_serializes_function_tool() {
    let req = CreateInteractionRequest {
        model: Some("gemini-3-flash-preview".to_string()),
        input: Input::Text("weather in Boston?".to_string()),
        tools: vec![Tool::function(
            "get_weather",
            "Get the current weather",
            json!({"type": "object", "properties": {"location": {"type": "string"}}}),
        )],
        ..Default::default()
    };
    let value = serde_json::to_value(&req).unwrap();
    let tool = &value["tools"][0];
    assert_eq!(tool["type"], json!("function"));
    assert_eq!(tool["name"], json!("get_weather"));
    assert_eq!(tool["parameters"]["type"], json!("object"));
}

#[test]
fn built_in_tools_serialize_by_discriminator() {
    let value = serde_json::to_value(Tool::CodeExecution).unwrap();
    assert_eq!(value, json!({ "type": "code_execution" }));

    let value = serde_json::to_value(Tool::UrlContext).unwrap();
    assert_eq!(value, json!({ "type": "url_context" }));
}

#[test]
fn multi_turn_steps_input_serializes() {
    let req = CreateInteractionRequest {
        model: Some("gemini-3.5-flash".to_string()),
        input: Input::Steps(vec![
            Step::UserInput { content: vec![Content::text("Hello!")] },
            Step::ModelOutput { content: vec![Content::text("Hi there!")] },
            Step::UserInput { content: vec![Content::text("Capital of France?")] },
        ]),
        ..Default::default()
    };
    let value = serde_json::to_value(&req).unwrap();
    let steps = value["input"].as_array().unwrap();
    assert_eq!(steps.len(), 3);
    assert_eq!(steps[0]["type"], json!("user_input"));
    assert_eq!(steps[0]["content"][0]["text"], json!("Hello!"));
    assert_eq!(steps[1]["type"], json!("model_output"));
}

#[test]
fn response_format_json_schema_serializes() {
    let fmt = ResponseFormat::json_schema(json!({
        "type": "object",
        "properties": { "summary": { "type": "string" } }
    }));
    let value = serde_json::to_value(&fmt).unwrap();
    assert_eq!(value["type"], json!("text"));
    assert_eq!(value["mime_type"], json!("application/json"));
    assert_eq!(value["schema"]["type"], json!("object"));
}

#[test]
fn function_result_step_serializes_with_call_id() {
    let step = Step::FunctionResult {
        call_id: "gth23981".to_string(),
        name: Some("get_weather".to_string()),
        result: json!({ "temperature": "72F" }),
        is_error: None,
        signature: None,
    };
    let value = serde_json::to_value(&step).unwrap();
    assert_eq!(value["type"], json!("function_result"));
    assert_eq!(value["call_id"], json!("gth23981"));
    assert_eq!(value["result"]["temperature"], json!("72F"));
    // is_error omitted when None.
    assert!(value.get("is_error").is_none());
}

// ── SSE event parsing ───────────────────────────────────────────────────

#[test]
fn parses_interaction_created_event() {
    let raw = json!({
        "event_type": "interaction.created",
        "interaction": {
            "id": "v1_abc",
            "model": "gemini-3-flash-preview",
            "status": "in_progress"
        },
        "event_id": "evt_123"
    });
    let event: InteractionSseEvent = serde_json::from_value(raw).unwrap();
    match event {
        InteractionSseEvent::InteractionCreated { interaction, event_id } => {
            assert_eq!(interaction.id, "v1_abc");
            assert_eq!(interaction.status, InteractionStatus::InProgress);
            assert_eq!(event_id.as_deref(), Some("evt_123"));
        }
        other => panic!("expected interaction.created, got {other:?}"),
    }
}

#[test]
fn parses_step_delta_text_event() {
    let raw = json!({
        "event_type": "step.delta",
        "index": 0,
        "delta": { "type": "text", "text": "Hello" }
    });
    let event: InteractionSseEvent = serde_json::from_value(raw).unwrap();
    assert_eq!(event.text_delta(), Some("Hello"));
    match event {
        InteractionSseEvent::StepDelta { index, delta, .. } => {
            assert_eq!(index, 0);
            assert_eq!(delta, StepDelta::Text { text: "Hello".to_string() });
        }
        other => panic!("expected step.delta, got {other:?}"),
    }
}

#[test]
fn parses_step_lifecycle_events() {
    let start: InteractionSseEvent = serde_json::from_value(json!({
        "event_type": "step.start",
        "index": 0,
        "step": { "type": "model_output" }
    }))
    .unwrap();
    assert!(matches!(start, InteractionSseEvent::StepStart { index: 0, .. }));

    let stop: InteractionSseEvent =
        serde_json::from_value(json!({ "event_type": "step.stop", "index": 0 })).unwrap();
    assert!(matches!(stop, InteractionSseEvent::StepStop { index: 0, .. }));
}

#[test]
fn parses_error_event() {
    let raw = json!({
        "event_type": "error",
        "error": { "message": "Result not found.", "code": "not_found" }
    });
    let event: InteractionSseEvent = serde_json::from_value(raw).unwrap();
    match event {
        InteractionSseEvent::Error { error, .. } => {
            assert_eq!(error.message, "Result not found.");
            assert_eq!(error.code.as_deref(), Some("not_found"));
        }
        other => panic!("expected error event, got {other:?}"),
    }
}

/// The delta shapes of <https://aistudio.google.com/docs/streaming#event-step-delta>, verbatim.
#[test]
fn parses_documented_step_delta_shapes() {
    let delta = |data: &str| match serde_json::from_str::<InteractionSseEvent>(data).unwrap() {
        InteractionSseEvent::StepDelta { delta, .. } => delta,
        other => panic!("expected step.delta, got {other:?}"),
    };

    assert_eq!(
        delta(
            r#"{"index": 0, "delta": {"type": "arguments_delta", "arguments": "{\"location\": \"San Francisco, CA\"}"}, "event_type": "step.delta"}"#
        ),
        StepDelta::ArgumentsDelta {
            arguments: Some(r#"{"location": "San Francisco, CA"}"#.to_string())
        }
    );
    assert_eq!(
        delta(
            r#"{"index": 0, "delta": {"type": "thought_summary", "content": {"type": "text", "text": "I need to find the GCD..."}}, "event_type": "step.delta"}"#
        ),
        StepDelta::ThoughtSummary { content: Some(Content::text("I need to find the GCD...")) }
    );
    assert_eq!(
        delta(
            r#"{"index":0,"delta":{"signature":"...","type":"thought_signature"},"event_type":"step.delta"}"#
        ),
        StepDelta::ThoughtSignature { signature: Some("...".to_string()) }
    );
    assert!(matches!(
        delta(
            r#"{"index": 0, "delta": {"type": "image", "mime_type": "image/jpeg", "data": "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAoHBwgHBgoICAgLCg..."}, "event_type": "step.delta"}"#
        ),
        StepDelta::Image(image) if image.mime_type.as_deref() == Some("image/jpeg")
    ));
    // A server-side tool's delta has no dedicated variant.
    assert!(matches!(
        delta(
            r#"{"index":0,"delta":{"signature":"...","type":"google_search_call","arguments":{"queries":["largest mountain in Europe"]}},"event_type":"step.delta"}"#
        ),
        StepDelta::Other(_)
    ));
}

/// A function call's name and id arrive on its `step.start`
/// (<https://aistudio.google.com/docs/streaming#event-step-start>).
#[test]
fn parses_documented_function_call_step_start() {
    let event: InteractionSseEvent = serde_json::from_str(
        r#"{"index": 0, "step": {"type": "function_call", "id":"un6k8t18", "name": "get_weather", "arguments":{}}, "event_type": "step.start"}"#,
    )
    .unwrap();
    assert_eq!(
        event,
        InteractionSseEvent::StepStart {
            index: 0,
            step: Step::FunctionCall {
                id: "un6k8t18".to_string(),
                name: "get_weather".to_string(),
                arguments: json!({}),
                signature: None,
            },
            event_id: None,
        }
    );
}

/// `requires_continuation` and its `continuation_token`
/// (<https://aistudio.google.com/docs/long-decode>), and a status a
/// later API revision adds, all parse.
#[test]
fn parses_continuation_and_unknown_statuses() {
    let interaction: Interaction = serde_json::from_value(json!({
        "id": "v1_hop",
        "status": "requires_continuation",
        "continuation_token": "CiQ4ZmQ3...",
        "steps": []
    }))
    .unwrap();
    assert_eq!(interaction.status, InteractionStatus::RequiresContinuation);
    assert!(interaction.status.is_terminal());
    assert_eq!(interaction.continuation_token.as_deref(), Some("CiQ4ZmQ3..."));

    let update: InteractionSseEvent = serde_json::from_value(json!({
        "event_type": "interaction.status_update",
        "interaction_id": "v1_hop",
        "status": "a_status_from_a_later_revision"
    }))
    .unwrap();
    let InteractionSseEvent::InteractionStatusUpdate { status, .. } = update else {
        panic!("expected interaction.status_update, got {update:?}");
    };
    assert_eq!(status, InteractionStatus::Unknown);
    assert!(!status.is_terminal() && !status.requires_action());
}

#[test]
fn unknown_sse_event_falls_back_to_other() {
    let raw = json!({ "event_type": "interaction.future_thing", "data": 1 });
    let event: InteractionSseEvent = serde_json::from_value(raw).unwrap();
    assert!(matches!(event, InteractionSseEvent::Other(_)));
}

/// `null` and missing usage counts read as zero instead of failing the interaction, in a
/// completed body and in the streamed `interaction.completed` event, and `raw` keeps the
/// usage object as sent.
#[test]
fn null_usage_counts_read_as_zero_and_keep_the_raw_object() {
    let usage = json!({
        "total_input_tokens": 12,
        "total_output_tokens": null,
        "total_thought_tokens": null,
        "total_tokens": null,
        "input_tokens_by_modality": [{ "modality": "text", "tokens": null }],
        "output_tokens_by_modality": null,
        "total_tool_use_tokens": 3,
        "billing_tier": "standard"
    });
    let body = json!({
        "id": "v1_usage",
        "status": "completed",
        "steps": [],
        "usage": usage
    });
    let interaction: Interaction = serde_json::from_value(body.clone()).unwrap();
    let parsed = interaction.usage.unwrap();
    assert_eq!(
        (parsed.total_input_tokens, parsed.total_output_tokens, parsed.total_tool_use_tokens),
        (12, 0, 3)
    );
    assert_eq!(parsed.input_tokens_by_modality[0].tokens, 0);
    assert!(parsed.output_tokens_by_modality.is_empty());
    assert_eq!(parsed.raw.as_ref(), Some(&usage));

    let event: InteractionSseEvent = serde_json::from_value(
        json!({ "event_type": "interaction.completed", "interaction": body }),
    )
    .unwrap();
    let InteractionSseEvent::InteractionCompleted { interaction, .. } = event else {
        panic!("expected interaction.completed, got {event:?}");
    };
    assert_eq!(interaction.usage.unwrap().raw, Some(usage));
}

/// GM-2: Vertex AI rejects a video block without a MIME type, so `video_uri` infers one.
#[test]
fn video_uri_infers_the_mime_type() {
    let mime = |uri: &str| match Content::video_uri(uri) {
        Content::Video(video) => video.mime_type,
        other => panic!("not a video block: {other:?}"),
    };
    assert_eq!(
        [
            mime("https://storage.googleapis.com/videos/ForBiggerBlazes.mp4"),
            mime("https://www.youtube.com/watch?v=9hE5-98ZeCg"),
            mime("gs://bucket/clip.MOV?generation=3"),
            mime("https://example.com/talk.webm#t=10"),
            mime("https://example.com/v1.2/clip"),
        ],
        ["video/mp4", "video/mp4", "video/mov", "video/webm", "video/mp4"]
            .map(|m| Some(m.to_string()))
    );
    assert_eq!(
        serde_json::to_value(Content::video_uri_with_mime("gs://bucket/clip", "video/mpeg"))
            .unwrap(),
        json!({"type": "video", "uri": "gs://bucket/clip", "mime_type": "video/mpeg"})
    );
}

/// GM-3: a modality this version does not know is skipped, not fatal, and kept in `raw`.
#[test]
fn an_unknown_usage_modality_is_kept_in_raw() {
    let raw = json!({
        "total_input_tokens": 12,
        "input_tokens_by_modality": [
            { "modality": "text", "tokens": 10 },
            { "modality": "hologram", "tokens": 2 }
        ]
    });
    let usage: adk_gemini::interactions::Usage = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(usage.input_tokens_by_modality.len(), 1);
    assert_eq!(usage.input_tokens_by_modality[0].tokens, 10);
    assert_eq!(usage.raw, Some(raw));

    let malformed = json!({ "input_tokens_by_modality": [{ "tokens": 2 }] });
    assert!(serde_json::from_value::<adk_gemini::interactions::Usage>(malformed).is_err());
}

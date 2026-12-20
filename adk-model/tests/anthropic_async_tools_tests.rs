//! Async tools on the Anthropic Messages API: a pending result goes out running beside the
//! `wait_20261101` tool, a `wait` call ends the turn, and the next message answers it.
#![cfg(feature = "anthropic")]

use adk_core::{
    Content, FunctionResponseData, Llm, LlmRequest, LlmResponse, OpaqueItem, Part,
    PendingToolResult,
};
use adk_model::anthropic::{AnthropicClient, AnthropicConfig, Effort};
use futures::TryStreamExt;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn reply(content: Value, stop_reason: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": "claude-opus-5-5",
        "content": content, "stop_reason": stop_reason,
        "stop_sequence": null, "usage": {"input_tokens": 3, "output_tokens": 1}
    }))
}

/// A conversation whose `run_tests` call `toolu_01` is still running as `job-12`.
fn running_call(model: &str) -> LlmRequest {
    let mut request = LlmRequest::new(
        model,
        vec![
            Content::new("user").with_text("Run the tests and tell me how they went."),
            Content {
                role: "model".to_string(),
                parts: vec![Part::FunctionCall {
                    name: "run_tests".to_string(),
                    args: json!({}),
                    id: Some("toolu_01".to_string()),
                    thought_signature: None,
                }],
            },
            Content {
                role: "user".to_string(),
                parts: vec![PendingToolResult::new("toolu_01", "run_tests", "job-12").to_part()],
            },
        ],
    );
    request.tools.insert(
        "run_tests".to_string(),
        json!({
            "name": "run_tests",
            "description": "Runs the test suite.",
            "parameters": {"type": "object", "properties": {}}
        }),
    );
    request
}

fn client_for(server: &MockServer, model: &str) -> AnthropicClient {
    AnthropicClient::new(AnthropicConfig::new("test-key", model).with_base_url(server.uri()))
        .unwrap()
}

async fn sent_bodies(server: &MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| serde_json::from_slice(&request.body).unwrap())
        .collect()
}

async fn respond(server: &MockServer, template: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(template)
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_pending_result_goes_out_running_beside_the_wait_tool() {
    let server = MockServer::start().await;
    respond(&server, reply(json!([{"type": "text", "text": "Started."}]), "end_turn")).await;
    let client = client_for(&server, "claude-opus-5-5");

    client
        .generate_content(running_call("claude-opus-5-5"), false)
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();

    let body = sent_bodies(&server).await.pop().unwrap();
    assert_eq!(body["tools"][1], json!({"type": "wait_20261101", "name": "wait"}));
    let result = &body["messages"][2]["content"][0];
    assert_eq!(
        (&result["tool_use_id"], &result["status"]),
        (&json!("toolu_01"), &json!("running"))
    );
    // The running text leads; the tool's own pending answer follows it.
    let content = result["content"].as_str().unwrap();
    assert!(content.starts_with("The call is still running as job-12.\n"), "{content}");
    assert!(content.contains("pending"), "{content}");
}

#[tokio::test]
async fn async_tools_turned_off_leave_the_pending_answer_as_it_is() {
    let server = MockServer::start().await;
    respond(&server, reply(json!([{"type": "text", "text": "Started."}]), "end_turn")).await;
    let client = client_for(&server, "claude-opus-5-5").with_async_tools(false);

    client
        .generate_content(running_call("claude-opus-5-5"), false)
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();

    let body = sent_bodies(&server).await.pop().unwrap();
    assert_eq!(body["tools"].as_array().map(Vec::len), Some(1));
    assert_eq!(body["messages"][2]["content"][0].get("status"), None);
}

#[tokio::test]
async fn a_wait_call_ends_the_turn_and_the_next_message_answers_it() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(reply(
            json!([
                {"type": "text", "text": "The tests are running."},
                {"type": "tool_use", "id": "toolu_02", "name": "wait", "input": {}}
            ]),
            "tool_use",
        ))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    respond(&server, reply(json!([{"type": "text", "text": "Still running."}]), "end_turn")).await;
    let client = client_for(&server, "claude-opus-5-5");

    let responses: Vec<LlmResponse> = client
        .generate_content(running_call("claude-opus-5-5"), false)
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    let turn = responses.last().unwrap();
    assert!(turn.turn_complete);
    let content = turn.content.clone().unwrap();
    assert!(!content.has_function_calls());
    let item = content.parts.iter().find_map(OpaqueItem::from_part).unwrap();
    assert_eq!((item.provider.as_str(), item.item_type.as_str()), ("anthropic", "wait_call"));

    let mut next = running_call("claude-opus-5-5");
    next.contents.push(content);
    next.contents.push(Content::new("user").with_text("Any news?"));
    client.generate_content(next, false).await.unwrap().try_collect::<Vec<_>>().await.unwrap();

    let body = sent_bodies(&server).await.pop().unwrap();
    assert_eq!(
        body["messages"][3]["content"],
        json!([
            {"type": "text", "text": "The tests are running."},
            {"type": "tool_use", "id": "toolu_02", "name": "wait", "input": {}}
        ])
    );
    let answer = &body["messages"][4]["content"];
    assert_eq!(answer[0]["tool_use_id"], "toolu_02");
    assert!(
        answer[0]["content"]
            .as_str()
            .unwrap()
            .starts_with("The wait ended without news. If a message from the user")
    );
    assert_eq!(answer[1], json!({"type": "text", "text": "Any news?"}));
}

#[tokio::test]
async fn a_late_result_after_a_wait_is_final_and_says_a_result_arrived() {
    let server = MockServer::start().await;
    respond(&server, reply(json!([{"type": "text", "text": "All 227 passed."}]), "end_turn")).await;
    let client = client_for(&server, "claude-opus-5-5");

    let mut late = running_call("claude-opus-5-5");
    late.contents.push(Content {
        role: "model".to_string(),
        parts: vec![
            Part::text_part("The tests are running."),
            OpaqueItem::new("anthropic", "wait_call", json!({"id": "toolu_02", "input": {}}))
                .to_part(),
        ],
    });
    late.contents.push(Content {
        role: "user".to_string(),
        parts: vec![
            PendingToolResult::new("toolu_01", "run_tests", "job-12")
                .complete(json!({"passed": 227})),
        ],
    });
    client.generate_content(late, false).await.unwrap().try_collect::<Vec<_>>().await.unwrap();

    let body = sent_bodies(&server).await.pop().unwrap();
    let answer = &body["messages"][4]["content"];
    assert_eq!(
        answer[0],
        json!({"type": "tool_result", "tool_use_id": "toolu_02", "content": "A result arrived."})
    );
    assert_eq!(answer[1]["tool_use_id"], "toolu_01");
    assert_eq!(answer[1].get("status"), None);
    assert_eq!(body["messages"][2]["content"][0]["status"], "running");
}

#[tokio::test]
async fn a_tool_named_wait_is_refused_when_async_tools_are_turned_on() {
    let server = MockServer::start().await;
    let client = client_for(&server, "claude-opus-5-5").with_async_tools(true);
    let mut request = running_call("claude-opus-5-5");
    request.tools.insert(
        "wait".to_string(),
        json!({"name": "wait", "description": "Waits.", "parameters": {"type": "object"}}),
    );

    let error = match client.generate_content(request, false).await {
        Ok(stream) => stream.try_collect::<Vec<_>>().await.unwrap_err(),
        Err(error) => error,
    };
    assert_eq!(error.code, "model.anthropic.wait_tool_conflict");
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_tool_named_wait_turns_automatic_async_tools_off_for_the_request() {
    let server = MockServer::start().await;
    respond(&server, reply(json!([{"type": "text", "text": "Started."}]), "end_turn")).await;
    let client = client_for(&server, "claude-opus-5-5");
    let mut request = running_call("claude-opus-5-5");
    request.tools.insert(
        "wait".to_string(),
        json!({"name": "wait", "description": "Waits.", "parameters": {"type": "object"}}),
    );

    client.generate_content(request, false).await.unwrap().try_collect::<Vec<_>>().await.unwrap();

    let body = sent_bodies(&server).await.pop().unwrap();
    assert!(body["tools"].as_array().unwrap().iter().all(|tool| tool["type"] != "wait_20261101"));
    assert_eq!(body["messages"][2]["content"][0].get("status"), None);
}

#[tokio::test]
#[ignore = "calls the Anthropic API; requires ANTHROPIC_API_KEY"]
async fn live_async_tool_runs_and_its_late_result_arrives() {
    let Ok(key) = std::env::var("ANTHROPIC_API_KEY") else { return };
    let model = "claude-sonnet-5-5";
    let client = AnthropicClient::new(AnthropicConfig::new(key, model).with_effort(Effort::Low))
        .unwrap()
        .with_async_tools(true);

    let first: Vec<LlmResponse> = client
        .generate_content(running_call(model), false)
        .await
        .expect("running result accepted")
        .try_collect()
        .await
        .expect("response parsed");
    let first = first.into_iter().rev().find_map(|response| response.content).unwrap();
    println!("{model}: while running {:?}", first.parts);

    let mut late = running_call(model);
    late.contents.push(first);
    late.contents.push(Content {
        role: "user".to_string(),
        parts: vec![Part::FunctionResponse {
            function_response: FunctionResponseData::new(
                "run_tests",
                json!({"passed": 227, "failed": 0}),
            ),
            id: Some("toolu_01".to_string()),
            annotations: None,
        }],
    });
    let second: Vec<LlmResponse> = client
        .generate_content(late, false)
        .await
        .expect("late result accepted")
        .try_collect()
        .await
        .expect("response parsed");
    let second = second.into_iter().rev().find_map(|response| response.content).unwrap();
    println!("{model}: after the late result {:?}", second.parts);
    assert!(second.parts.iter().any(|part| matches!(part, Part::Text { .. })));
}

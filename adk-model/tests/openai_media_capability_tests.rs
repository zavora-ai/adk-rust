//! Audio and video input on the Responses wire follow the model's capability row: a model whose
//! row says `Unsupported` refuses the part before sending.

#![cfg(feature = "openai")]

use adk_core::{
    Content, ErrorCategory, FunctionResponseData, InlineDataPart, Llm, LlmRequest, Part,
};
use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig};
use adk_model::retry::RetryConfig;
use futures::TryStreamExt;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "resp_1", "object": "response", "created_at": 0, "model": "gpt-6.3-astra",
            "status": "completed",
            "output": [{"type": "message", "id": "msg_1", "role": "assistant",
                "status": "completed",
                "content": [{"type": "output_text", "text": "ok", "annotations": []}]}],
            "usage": {"input_tokens": 1, "input_tokens_details": {"cached_tokens": 0},
                "output_tokens": 1, "output_tokens_details": {"reasoning_tokens": 0},
                "total_tokens": 2}
        })))
        .mount(&server)
        .await;
    server
}

/// The outcome of sending `parts` to `model`, with the number of requests the server received.
async fn send(model: &str, parts: Vec<Part>) -> (Result<(), adk_core::AdkError>, usize) {
    let server = server().await;
    let client = OpenAIResponsesClient::new(
        OpenAIResponsesConfig::new("test-key", model).with_base_url(server.uri()),
    )
    .unwrap()
    .with_retry_config(RetryConfig::disabled());
    let request = LlmRequest::new(model, vec![Content { role: "user".to_string(), parts }]);
    let result = async {
        client.generate_content(request, false).await?.try_collect::<Vec<_>>().await.map(drop)
    }
    .await;
    (result, server.received_requests().await.unwrap().len())
}

fn video() -> Part {
    Part::FileData {
        mime_type: "video/mp4".to_string(),
        file_uri: "file-vid1".to_string(),
        annotations: None,
    }
}

fn tool_audio() -> Part {
    Part::FunctionResponse {
        function_response: FunctionResponseData::with_inline_data(
            "record",
            json!({"ok": true}),
            vec![InlineDataPart {
                mime_type: "audio/wav".to_string(),
                data: vec![0; 4],
                uri: None,
                annotations: None,
            }],
        ),
        id: Some("call_1".to_string()),
        annotations: None,
    }
}

#[tokio::test]
async fn a_model_without_audio_or_video_input_refuses_the_part_before_sending() {
    for (part, code) in [
        (
            Part::inline_data("audio/pcm;rate=16000", vec![0; 8]),
            "model.openai_responses.audio_input_unsupported",
        ),
        (tool_audio(), "model.openai_responses.audio_input_unsupported"),
        (video(), "model.openai_responses.video_input_unsupported"),
    ] {
        let (result, sent) = send("gpt-6.2-sol", vec![part]).await;
        let error = result.expect_err("the part is refused");
        assert_eq!((error.category, error.code, sent), (ErrorCategory::InvalidInput, code, 0));
    }
}

#[tokio::test]
async fn gpt_6_3_astra_and_models_without_a_row_send_audio_and_video() {
    for model in ["gpt-6.3-astra", "my-fine-tune"] {
        let (result, sent) =
            send(model, vec![Part::inline_data("audio/pcm;rate=16000", vec![0; 8]), video()]).await;
        assert_eq!((result.map_err(|error| error.code), sent), (Ok(()), 1), "{model}");
    }
}

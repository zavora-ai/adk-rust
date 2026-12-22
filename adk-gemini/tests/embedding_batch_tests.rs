//! A batch of embeddings is sent within the API's limit of 100 contents per request.

use adk_gemini::{Gemini, Model};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

/// Answers each text with its own number, and refuses a batch the API refuses.
fn embed(request: &Request) -> ResponseTemplate {
    let body: Value = request.body_json().unwrap();
    let requests = body["requests"].as_array().unwrap();
    if requests.len() > 100 {
        return ResponseTemplate::new(400).set_body_json(json!({ "error": {
            "code": 400,
            "message": "at most 100 requests can be in one batch",
            "status": "INVALID_ARGUMENT",
        }}));
    }
    let embeddings: Vec<Value> = requests
        .iter()
        .map(|request| {
            let text = request["content"]["parts"][0]["text"].as_str().unwrap();
            json!({ "values": [text.parse::<f32>().unwrap()] })
        })
        .collect();
    ResponseTemplate::new(200).set_body_json(json!({ "embeddings": embeddings }))
}

#[tokio::test]
async fn a_batch_over_the_limit_is_embedded_in_order_over_several_requests() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/models/gemini-embedding-2:batchEmbedContents"))
        .respond_with(embed)
        .expect(3)
        .mount(&server)
        .await;
    let client = Gemini::with_model_and_base_url(
        "test-key",
        Model::GeminiEmbedding2,
        format!("{}/v1beta/", server.uri()).parse().unwrap(),
    )
    .unwrap();

    let texts: Vec<String> = (0..201).map(|number| number.to_string()).collect();
    let response = client.embed_content().with_chunks(texts).execute_batch().await.unwrap();

    let values: Vec<Vec<f32>> =
        response.embeddings.into_iter().map(|embedding| embedding.values).collect();
    assert_eq!(values, (0..201).map(|number| vec![number as f32]).collect::<Vec<_>>());
}

//! DeepSeek Files API: the multipart upload sends `purpose` and the lifetime before the file,
//! and list, retrieve and delete read the OpenAI-style answers.
#![cfg(feature = "deepseek")]

use std::time::Duration;

use adk_model::deepseek::{DeepSeekConfig, DeepSeekFilePurpose, DeepSeekFiles};
use serde_json::json;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn stored() -> serde_json::Value {
    json!({
        "id": "file-api-1", "object": "file", "bytes": 3, "created_at": 1_766_000_000,
        "expires_at": 1_766_086_400, "filename": "report.pdf", "purpose": "user_data"
    })
}

fn files(server: &MockServer) -> DeepSeekFiles {
    DeepSeekFiles::new(DeepSeekConfig::v4_flash("sk-key").with_base_url(server.uri())).unwrap()
}

#[tokio::test]
async fn an_upload_sends_purpose_and_lifetime_before_the_file() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/files"))
        .and(header("authorization", "Bearer sk-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(stored()))
        .mount(&server)
        .await;

    let file = files(&server)
        .upload(
            b"pdf".to_vec(),
            "report.pdf",
            "application/pdf",
            DeepSeekFilePurpose::UserData,
            Some(Duration::from_secs(86_400)),
        )
        .await
        .unwrap();
    assert_eq!((file.id.as_str(), file.expires_at), ("file-api-1", Some(1_766_086_400)));

    let requests = server.received_requests().await.unwrap();
    let body = String::from_utf8_lossy(&requests[0].body);
    let position = |name: &str| body.find(&format!("name=\"{name}\"")).unwrap();
    assert!(position("purpose") < position("file"));
    assert!(position("expires_after[seconds]") < position("file"));
    assert!(body.contains("name=\"purpose\"\r\n\r\nuser_data\r\n"));
    assert!(body.contains("name=\"expires_after[anchor]\"\r\n\r\ncreated_at\r\n"));
    assert!(body.contains("name=\"expires_after[seconds]\"\r\n\r\n86400\r\n"));
}

#[tokio::test]
async fn a_lifetime_outside_an_hour_to_thirty_days_is_refused_before_sending() {
    let server = MockServer::start().await;
    let error = files(&server)
        .upload(
            b"pdf".to_vec(),
            "report.pdf",
            "application/pdf",
            DeepSeekFilePurpose::TextRecognition,
            Some(Duration::from_secs(60)),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "model.deepseek.invalid_file_expiry");
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn list_get_and_delete_read_the_answers() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/files"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"object": "list", "data": [stored()]})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/files/file-api-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(stored()))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/files/file-api-1"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"id": "file-api-1", "object": "file", "deleted": true})),
        )
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/files/file-api-gone"))
        .respond_with(
            ResponseTemplate::new(404).set_body_json(json!({"error": {"message": "no such file"}})),
        )
        .mount(&server)
        .await;

    let client = files(&server);
    let listed = client.list().await.unwrap();
    let fetched = client.get("file-api-1").await.unwrap();
    assert_eq!(listed, vec![fetched.clone()]);
    assert_eq!(fetched.filename.as_deref(), Some("report.pdf"));
    client.delete("file-api-1").await.unwrap();

    let missing = client.delete("file-api-gone").await.unwrap_err();
    assert_eq!(
        (missing.code, missing.details.upstream_status_code),
        ("model.deepseek.api_error", Some(404))
    );
    let invalid = client.get("../user/balance").await.unwrap_err();
    assert_eq!(invalid.code, "model.deepseek.invalid_file_id");
}

#[tokio::test]
async fn an_oversized_answer_is_refused_instead_of_read_whole() {
    let server = MockServer::start().await;
    let oversized =
        format!("{{\"object\":\"list\",\"data\":[],\"pad\":\"{}\"}}", "x".repeat(17 << 20));
    Mock::given(method("GET"))
        .and(path("/files"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(oversized, "application/json"))
        .mount(&server)
        .await;
    let error = files(&server).list().await.unwrap_err();
    assert_eq!(error.code, "model.deepseek.response_too_large");
}

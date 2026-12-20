//! Wire tests of the generally available Files and Skills endpoints, against the request and
//! response shapes of the Files guide and the Skills API reference.

use adk_anthropic::{Anthropic, FileListParams, SkillFile};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Answers one request with `response_body` and returns the raw request it read.
async fn serve_once(response_body: &'static str) -> (String, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0_u8; 8192];
        loop {
            let read = socket.read(&mut buffer).await.unwrap();
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
            let Some(header_end) = request.windows(4).position(|window| window == b"\r\n\r\n")
            else {
                continue;
            };
            let content_length = String::from_utf8_lossy(&request[..header_end])
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap_or_default();
            if request.len() >= header_end + 4 + content_length {
                break;
            }
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{response_body}",
            response_body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        String::from_utf8_lossy(&request).into_owned()
    });
    (format!("http://{address}"), server)
}

fn client(base_url: String) -> Anthropic {
    Anthropic::new(Some("test-key".to_string())).unwrap().with_base_url(base_url).unwrap()
}

fn request_line(request: &str) -> &str {
    request.lines().next().unwrap()
}

const FILE: &str = r#"{
  "id": "file_011CNha8iCJcU1wXNR6q4V8w",
  "type": "file",
  "filename": "report.pdf",
  "mime_type": "application/pdf",
  "size_bytes": 1024,
  "created_at": "2026-12-01T10:00:00Z",
  "downloadable": false,
  "expires_at": "2026-12-02T10:00:00Z"
}"#;

const FILE_PAGE: &str = r#"{
  "data": [{
    "id": "file_011CNha8iCJcU1wXNR6q4V8w",
    "type": "file",
    "filename": "report.pdf",
    "mime_type": "application/pdf",
    "size_bytes": 1024,
    "created_at": "2026-12-01T10:00:00Z",
    "downloadable": false,
    "expires_at": null
  }],
  "next_page": "page_token_2"
}"#;

#[tokio::test]
async fn a_files_page_sends_the_page_token_and_reads_next_page() {
    let (base_url, server) = serve_once(FILE_PAGE).await;
    let page = client(base_url)
        .list_files_page(&FileListParams::new().with_limit(100).with_page("page_token_1"))
        .await
        .unwrap();

    assert_eq!(page.next_page.as_deref(), Some("page_token_2"));
    assert_eq!(page.data[0].size_bytes, 1024);
    assert_eq!(page.data[0].expires_at, None);
    let request = server.await.unwrap();
    assert_eq!(request_line(&request), "GET /v1/files?page=page_token_1&limit=100 HTTP/1.1");
    assert!(!request.to_ascii_lowercase().contains("anthropic-beta"));
}

#[tokio::test]
async fn files_by_id_send_each_id_and_leave_their_limits_to_the_api() {
    let (base_url, server) = serve_once(FILE_PAGE).await;
    let client = client(base_url);
    client.list_files_page(&FileListParams::ids(["file_1", "file_2"])).await.unwrap();
    let request = server.await.unwrap();
    assert_eq!(request_line(&request), "GET /v1/files?ids%5B%5D=file_1&ids%5B%5D=file_2 HTTP/1.1");

    let (base_url, server) = serve_once(FILE_PAGE).await;
    let many = FileListParams::ids((0..101).map(|index| format!("file_{index}")));
    crate::client(base_url).list_files_page(&many).await.unwrap();
    assert!(request_line(&server.await.unwrap()).contains("ids%5B%5D=file_100"));
}

#[tokio::test]
#[allow(deprecated)] // The deprecated method keeps reading the GA page it is pointed at.
async fn the_existing_list_files_reads_the_generally_available_page() {
    let (base_url, _server) = serve_once(FILE_PAGE).await;
    let list = client(base_url).list_files(None, None, None).await.unwrap();
    assert!(!list.has_more);
    assert_eq!(list.data[0].size, 1024);
    assert_eq!(list.data[0].created_at, 1_796_119_200);
}

#[tokio::test]
async fn an_upload_with_an_expiry_sends_expires_in_seconds() {
    let (base_url, server) = serve_once(FILE).await;
    let client = client(base_url);
    let file = client
        .upload_file_with_expiry(b"hello".to_vec(), "application/pdf", "report.pdf", Some(86_400))
        .await
        .unwrap();
    assert_eq!(file.expires_at.as_deref(), Some("2026-12-02T10:00:00Z"));

    let request = server.await.unwrap();
    assert_eq!(request_line(&request), "POST /v1/files HTTP/1.1");
    let lower = request.to_ascii_lowercase();
    assert!(lower.contains("content-type: multipart/form-data; boundary="));
    assert!(!lower.contains("content-type: application/json"));
    assert!(request.contains("name=\"expires_in_seconds\"\r\n\r\n86400\r\n"));
    assert!(request.contains("name=\"file\"; filename=\"report.pdf\""));

    // The documented range is unverified, so the API decides on any value.
    let (base_url, server) = serve_once(FILE).await;
    crate::client(base_url)
        .upload_file_with_expiry(b"x".to_vec(), "text/plain", "x.txt", Some(60))
        .await
        .unwrap();
    assert!(server.await.unwrap().contains("name=\"expires_in_seconds\"\r\n\r\n60\r\n"));
}

/// The response sample of Create Skill.
const SKILL: &str = r#"{
  "id": "skill_01JAbcdefghijklmnopqrstuvw",
  "created_at": "2024-10-30T23:58:27.427722Z",
  "display_name": "display_name",
  "latest_version_id": "latest_version_id",
  "source": {"type": "custom"},
  "type": "skill",
  "updated_at": "2024-10-30T23:58:27.427722Z"
}"#;

#[tokio::test]
async fn a_skill_is_created_from_files_parts() {
    let (base_url, server) = serve_once(SKILL).await;
    let client = client(base_url);
    let skill = client
        .create_skill_files(
            vec![
                SkillFile::new("report-writer/SKILL.md", "---\nname: report-writer\n---\n"),
                SkillFile::new("report-writer/template.md", "# Weekly report"),
            ],
            Some("Report writer"),
        )
        .await
        .unwrap();
    assert_eq!(skill.latest_version_id, "latest_version_id");
    assert_eq!(skill.source.source_type, "custom");

    let request = server.await.unwrap();
    assert_eq!(request_line(&request), "POST /v1/skills HTTP/1.1");
    assert!(request.contains("name=\"files[]\"; filename=\"report-writer/SKILL.md\""));
    assert!(request.contains("name=\"files[]\"; filename=\"report-writer/template.md\""));
    assert!(request.contains("name=\"display_name\"\r\n\r\nReport writer\r\n"));
    assert!(!request.contains("base64"));

    let error = client.create_skill_files(Vec::new(), None).await.unwrap_err();
    assert!(matches!(error, adk_anthropic::Error::Validation { .. }));
}

#[tokio::test]
async fn a_skill_version_is_a_new_upload() {
    const VERSION: &str = r#"{
      "id": "id",
      "created_at": "2024-10-30T23:58:27.427722Z",
      "description": "description",
      "name": "name",
      "skill_id": "skill_01JAbcdefghijklmnopqrstuvw",
      "type": "skill_version"
    }"#;
    let (base_url, server) = serve_once(VERSION).await;
    let version = client(base_url)
        .create_skill_version(
            "skill_01JAbcdefghijklmnopqrstuvw",
            vec![SkillFile::new("name/SKILL.md", "---\nname: name\n---\n")],
        )
        .await
        .unwrap();
    assert_eq!(version.skill_id, "skill_01JAbcdefghijklmnopqrstuvw");
    let request = server.await.unwrap();
    assert_eq!(
        request_line(&request),
        "POST /v1/skills/skill_01JAbcdefghijklmnopqrstuvw/versions HTTP/1.1"
    );
    assert!(!request.contains("name=\"display_name\""));
}

#[tokio::test]
async fn skills_and_versions_list_by_page() {
    let (base_url, server) = serve_once(r#"{"data": [], "next_page": null}"#).await;
    let page = client(base_url).list_skills_page(Some("token"), Some(50), Some("custom")).await;
    assert!(page.unwrap().next_page.is_none());
    let request = server.await.unwrap();
    assert_eq!(request_line(&request), "GET /v1/skills?page=token&limit=50&source=custom HTTP/1.1");

    let (base_url, server) = serve_once(r#"{"data": [], "next_page": null}"#).await;
    client(base_url).list_skill_versions("skill_1", None, Some(10)).await.unwrap();
    let request = server.await.unwrap();
    assert_eq!(request_line(&request), "GET /v1/skills/skill_1/versions?limit=10 HTTP/1.1");
}

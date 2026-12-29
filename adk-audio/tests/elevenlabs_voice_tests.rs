//! `ElevenLabsTts` speaks only with a voice the caller or the account names (#1707).
#![cfg(feature = "tts")]

use adk_audio::{AudioError, CloudTtsConfig, ElevenLabsTts, TtsProvider, TtsRequest};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// Answers one request with each of `answers`, in order, and returns the requests' first lines.
async fn api(answers: Vec<(&'static str, Value)>) -> (ElevenLabsTts, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let server = tokio::spawn(async move {
        let mut requests = Vec::new();
        for (status, body) in answers {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut request = Vec::new();
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let mut chunk = [0; 1024];
                let read = socket.read(&mut chunk).await.expect("request");
                assert_ne!(read, 0, "the request ended early");
                request.extend_from_slice(&chunk[..read]);
            }
            let request = String::from_utf8_lossy(&request);
            assert!(request.contains("xi-api-key: test-key"), "{request}");
            requests.push(request.lines().next().unwrap_or_default().to_string());
            let body = body.to_string();
            let head = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(format!("{head}{body}").as_bytes()).await.expect("answer");
        }
        requests
    });
    (ElevenLabsTts::new(CloudTtsConfig::new("test-key").with_base_url(base)), server)
}

fn message(error: AudioError) -> String {
    match error {
        AudioError::Tts { provider, message } if provider == "elevenlabs" => message,
        other => panic!("expected an ElevenLabs error, got {other:?}"),
    }
}

#[tokio::test]
async fn a_request_without_a_voice_fails_before_it_is_sent() {
    // Nothing listens here, so a request that is sent fails with a connection error instead.
    let tts = ElevenLabsTts::new(CloudTtsConfig::new("key").with_base_url("http://127.0.0.1:9"));
    let request = TtsRequest { text: "habari".into(), ..Default::default() };

    assert!(tts.voice_catalog().is_empty());
    let Err(batch) = tts.synthesize(&request).await else { panic!("no voice was selected") };
    let Err(stream) = tts.synthesize_stream(&request).await else {
        panic!("no voice was selected")
    };
    for error in [message(batch), message(stream)] {
        assert!(error.contains("no voice selected") && error.contains("load_voices"), "{error}");
    }
}

#[tokio::test]
async fn load_voices_reads_every_page_of_the_account() {
    let (tts, server) = api(vec![
        (
            "200 OK",
            json!({
                "voices": [
                    { "voice_id": "v1", "name": "Amina", "labels": { "gender": "female", "language": "sw" } },
                    { "voice_id": "v2", "name": "Otis", "labels": {}, "verified_languages": [{ "language": "en", "model_id": "m" }] },
                ],
                "has_more": true, "total_count": 3, "next_page_token": "page/2",
            }),
        ),
        (
            "200 OK",
            json!({ "voices": [{ "voice_id": "v3", "verified_languages": null }], "has_more": false, "total_count": 3, "next_page_token": null }),
        ),
        ("200 OK", json!("audio")),
    ])
    .await;
    let tts = tts.load_voices().await.expect("the voices load");

    let catalog: Vec<_> = tts
        .voice_catalog()
        .iter()
        .map(|v| (v.id.as_str(), v.name.as_str(), v.language.as_str(), v.gender.as_deref()))
        .collect();
    assert_eq!(
        catalog,
        [
            ("v1", "Amina", "sw", Some("female")),
            ("v2", "Otis", "en", None),
            ("v3", "v3", "und", None),
        ]
    );

    let request = TtsRequest { text: "habari".into(), ..Default::default() };
    tts.synthesize(&request).await.expect("the first loaded voice speaks");
    assert_eq!(
        server.await.expect("server"),
        [
            "GET /v2/voices?page_size=100 HTTP/1.1",
            "GET /v2/voices?page_size=100&next_page_token=page%2F2 HTTP/1.1",
            "POST /v1/text-to-speech/v1?output_format=pcm_24000 HTTP/1.1",
        ]
    );
}

#[tokio::test]
async fn load_voices_reports_a_refused_key() {
    let (tts, _server) = api(vec![("401 Unauthorized", json!({}))]).await;
    let Err(error) = tts.load_voices().await else { panic!("the key was refused") };
    assert_eq!(message(error), "listing voices: HTTP 401 Unauthorized");
}

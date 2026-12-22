//! The input digest format is a contract: receipts and turn journals store digests, so the
//! fixed vectors here must never change under the `v1` prefix.
//!
//! The vectors were computed by a separate implementation of the documented format. The
//! property tests compare the streamed digest with a reference that builds the JSON tree of
//! each line, on requests of every part kind.

use adk_core::{
    BlobResourceContents, Content, DecisionRequest, Effort, EmbeddedResource, FileDataPart,
    FunctionResponseData, GenerateContentConfig, InlineDataPart, LlmRequest, NamedQuestion, Part,
    QuestionKind, Receipt, TextResourceContents,
};
use proptest::prelude::*;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The documented canonical text of `value`.
fn canonical(value: &Value) -> String {
    match value {
        Value::Null | Value::Bool(_) => value.to_string(),
        // serde_json escapes a string exactly as the format does.
        Value::String(_) => value.to_string(),
        Value::Number(number) => {
            if let Some(integer) = number.as_i128() {
                return integer.to_string();
            }
            let double = number.as_f64().unwrap();
            if double.fract() == 0.0 && (-(2f64.powi(63))..2f64.powi(64)).contains(&double) {
                format!("{}", double as i128)
            } else {
                format!("0x{:016x}", double.to_bits())
            }
        }
        Value::Array(items) => {
            format!("[{}]", items.iter().map(canonical).collect::<Vec<_>>().join(","))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let members: Vec<String> = keys
                .into_iter()
                .map(|key| format!("{}:{}", Value::from(key.as_str()), canonical(&map[key])))
                .collect();
            format!("{{{}}}", members.join(","))
        }
    }
}

/// Puts the digest of the bytes in place of `media`'s `data` array and drops unset fields.
fn settle_media(media: &mut Map<String, Value>) {
    if let Some(Value::Array(bytes)) = media.get("data") {
        let bytes: Vec<u8> = bytes.iter().map(|byte| byte.as_u64().unwrap() as u8).collect();
        media.insert("data".into(), json!(format!("sha256:{}", sha256_hex(&bytes))));
    }
    if media.get("annotations") == Some(&Value::Null) {
        media.remove("annotations");
    }
}

fn reference_content(content: &Content) -> Value {
    let mut line = serde_json::to_value(content).unwrap();
    for part in line["parts"].as_array_mut().unwrap() {
        let part = part.as_object_mut().unwrap();
        settle_media(part);
        if let Some(Value::Object(resource)) = part.get_mut("resource") {
            settle_media(resource);
        }
        if let Some(Value::Object(response)) = part.get_mut("functionResponse") {
            for list in ["inline_data", "file_data"] {
                for media in
                    response.get_mut(list).and_then(Value::as_array_mut).into_iter().flatten()
                {
                    settle_media(media.as_object_mut().unwrap());
                }
            }
        }
    }
    line
}

/// The digest of `request`, built from JSON trees by the documented rules.
fn reference(request: &LlmRequest) -> String {
    let mut head = Map::new();
    head.insert("model".into(), json!(request.model));
    if let Some(config) = &request.config {
        let mut config = serde_json::to_value(config).unwrap();
        config.as_object_mut().unwrap().retain(|_, value| !value.is_null());
        head.insert("config".into(), config);
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|(name, declaration)| json!({ "name": name, "declaration": declaration }))
            .collect();
        head.insert("tools".into(), Value::Array(tools));
    }
    let mut lines = vec![Value::Object(head)];
    lines.extend(request.contents.iter().map(reference_content));
    if let Some(previous) = &request.previous_response_id {
        lines.push(json!({ "previousResponseId": previous }));
    }
    let text: String = lines.iter().map(|line| canonical(line) + "\n").collect();
    format!("v1:sha256:{}", sha256_hex(text.as_bytes()))
}

fn text() -> impl Strategy<Value = String> {
    prop_oneof![
        "[a-z]{0,8}",
        // Escapes, control characters, line ends and text outside the basic plane.
        proptest::collection::vec(any::<char>(), 0..12)
            .prop_map(|chars| chars.into_iter().collect()),
        proptest::collection::vec(
            prop::sample::select(vec![
                '"', '\\', '\n', '\r', '\t', '\u{8}', '\u{c}', '\u{0}', '\u{1f}', '\u{7f}', 'é',
                '🎨'
            ]),
            0..8
        )
        .prop_map(|chars| chars.into_iter().collect()),
        // Longer than the hasher's buffer.
        (4_000usize..9_000).prop_map(|length| "x\"".repeat(length / 2)),
    ]
}

fn json_value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        any::<u64>().prop_map(Value::from),
        any::<f64>().prop_map(Value::from),
        (-1_000i32..1_000).prop_map(|integral| Value::from(f64::from(integral))),
        text().prop_map(Value::from),
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..4).prop_map(Value::from),
            proptest::collection::vec((text(), inner), 0..4)
                .prop_map(|members| Value::Object(members.into_iter().collect())),
        ]
    })
}

fn bytes() -> impl Strategy<Value = Vec<u8>> {
    proptest::collection::vec(any::<u8>(), 0..40)
}

fn inline() -> impl Strategy<Value = InlineDataPart> {
    (text(), bytes(), proptest::option::of(text()), proptest::option::of(json_value())).prop_map(
        |(mime_type, data, uri, annotations)| InlineDataPart { mime_type, data, uri, annotations },
    )
}

fn file() -> impl Strategy<Value = FileDataPart> {
    (text(), text(), proptest::option::of(json_value())).prop_map(
        |(mime_type, file_uri, annotations)| FileDataPart { mime_type, file_uri, annotations },
    )
}

fn part() -> impl Strategy<Value = Part> {
    let some_text = || proptest::option::of(text());
    prop_oneof![
        (text(), some_text())
            .prop_map(|(thinking, signature)| Part::Thinking { thinking, signature }),
        text().prop_map(|text| Part::Text { text }),
        inline().prop_map(|InlineDataPart { mime_type, data, uri, annotations }| {
            Part::InlineData { mime_type, data, uri, annotations }
        }),
        file().prop_map(|FileDataPart { mime_type, file_uri, annotations }| Part::FileData {
            mime_type,
            file_uri,
            annotations
        }),
        (text(), json_value(), some_text(), some_text()).prop_map(
            |(name, args, id, thought_signature)| Part::FunctionCall {
                name,
                args,
                id,
                thought_signature
            }
        ),
        (
            text(),
            json_value(),
            proptest::collection::vec(inline(), 0..3),
            proptest::collection::vec(file(), 0..3),
            some_text(),
            proptest::option::of(json_value()),
        )
            .prop_map(|(name, response, inline_data, file_data, id, annotations)| {
                Part::FunctionResponse {
                    function_response: FunctionResponseData {
                        name,
                        response,
                        inline_data,
                        file_data,
                    },
                    id,
                    annotations,
                }
            }),
        json_value().prop_map(|server_tool_call| Part::ServerToolCall { server_tool_call }),
        json_value()
            .prop_map(|server_tool_response| Part::ServerToolResponse { server_tool_response }),
        (text(), some_text(), text()).prop_map(|(uri, mime_type, text)| Part::EmbeddedResource {
            resource: EmbeddedResource::Text(TextResourceContents { uri, mime_type, text }),
        }),
        (text(), some_text(), bytes()).prop_map(|(uri, mime_type, data)| Part::EmbeddedResource {
            resource: EmbeddedResource::Blob(BlobResourceContents { uri, mime_type, data }),
        }),
    ]
}

fn content() -> impl Strategy<Value = Content> {
    (text(), proptest::collection::vec(part(), 0..4))
        .prop_map(|(role, parts)| Content { role, parts })
}

fn config() -> impl Strategy<Value = GenerateContentConfig> {
    let float = || proptest::option::of(-4.0f32..4.0);
    (
        (float(), float(), float(), float()),
        (
            proptest::option::of(any::<i32>()),
            proptest::option::of(any::<i32>()),
            proptest::option::of(any::<i64>()),
            proptest::option::of(any::<u8>()),
        ),
        proptest::collection::vec(text(), 0..3),
        proptest::option::of(json_value()),
        proptest::option::of(proptest::collection::vec(text(), 0..3)),
        proptest::option::of(text()),
        proptest::option::of(prop::sample::select(vec![Effort::Low, Effort::Medium, Effort::High])),
        proptest::collection::vec((text(), json_value()), 0..3),
    )
        .prop_map(
            |(
                (temperature, top_p, frequency_penalty, presence_penalty),
                (top_k, max_output_tokens, seed, top_logprobs),
                stop_sequences,
                response_schema,
                response_modalities,
                cached_content,
                effort,
                extensions,
            )| GenerateContentConfig {
                temperature,
                top_p,
                top_k,
                frequency_penalty,
                presence_penalty,
                max_output_tokens,
                seed,
                top_logprobs,
                stop_sequences,
                response_schema,
                response_modalities,
                cached_content,
                effort,
                extensions: extensions.into_iter().collect(),
            },
        )
}

fn request() -> impl Strategy<Value = LlmRequest> {
    (
        text(),
        proptest::collection::vec(content(), 0..5),
        proptest::option::of(config()),
        proptest::collection::vec((text(), json_value()), 0..3),
        proptest::option::of(text()),
    )
        .prop_map(|(model, contents, config, tools, previous_response_id)| {
            let mut request = LlmRequest::new(model, contents);
            request.config = config;
            for (name, declaration) in tools {
                request.tools.insert(name, declaration);
            }
            request.previous_response_id = previous_response_id;
            request
        })
}

/// Stores `request` as JSON text and loads it again, as another process would.
fn reloaded(request: &LlmRequest) -> LlmRequest {
    let text = serde_json::to_string(request).unwrap();
    let mut loaded: LlmRequest = serde_json::from_str(&text).unwrap();
    // `tools` is not serialized with a request.
    loaded.tools = request.tools.clone();
    loaded
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// Streaming the request into the hash gives what the documented rules give.
    #[test]
    fn a_streamed_digest_equals_the_documented_one(request in request()) {
        prop_assert_eq!(Receipt::digest_request(&request), reference(&request));
    }

    #[test]
    fn a_json_digest_equals_the_documented_one(body in json_value()) {
        let text = canonical(&body) + "\n";
        prop_assert_eq!(
            Receipt::digest_json(&body),
            format!("v1:sha256:{}", sha256_hex(text.as_bytes()))
        );
    }

    /// `canonical_part` gives a part the JSON the request digest streams for it.
    #[test]
    fn a_canonical_part_is_what_the_request_digest_hashes(part in part()) {
        let content = reference_content(&Content { role: "user".into(), parts: vec![part.clone()] });
        prop_assert_eq!(canonical(&Receipt::canonical_part(&part)), canonical(&content["parts"][0]));
    }

    /// Appending, dropping or splitting contents is another input, however the text falls.
    #[test]
    fn content_boundaries_are_part_of_the_input(first in text(), second in text()) {
        prop_assume!(!second.is_empty());
        let ask = |texts: Vec<Vec<&str>>| {
            let contents = texts
                .into_iter()
                .map(|parts| parts.into_iter().fold(Content::new("user"), |c, text| c.with_text(text)))
                .collect();
            Receipt::digest_request(&LlmRequest::new("m", contents))
        };
        let joined = format!("{first}{second}");
        let digests = [
            ask(vec![vec![&first], vec![&second]]),
            ask(vec![vec![&first, &second]]),
            ask(vec![vec![&joined]]),
            ask(vec![vec![&first]]),
        ];
        for (index, digest) in digests.iter().enumerate() {
            prop_assert!(!digests[index + 1..].contains(digest));
        }
    }
}

/// A request that went through a store digests as it did before.
#[test]
fn a_stored_and_reloaded_request_keeps_its_digest() {
    let request = every_kind();
    assert_eq!(Receipt::digest_request(&reloaded(&request)), Receipt::digest_request(&request));

    // An optional field holding `null` is unset once it was stored.
    let mut request = request;
    request.contents[0].parts.push(Part::InlineData {
        mime_type: "image/png".into(),
        data: vec![1],
        uri: None,
        annotations: Some(Value::Null),
    });
    request.config.as_mut().unwrap().response_schema = Some(Value::Null);
    assert_eq!(Receipt::digest_request(&reloaded(&request)), Receipt::digest_request(&request));
}

/// One request with every part kind and most settings.
fn every_kind() -> LlmRequest {
    let mut request = LlmRequest::new(
        "gpt-6.3-astra",
        vec![
            Content::new("user")
                .with_text("draw \"it\"\n\tnow \u{1} é 🎨")
                .with_inline_data("image/png", vec![0x89, 0x50, 0x4e, 0x47]),
            Content {
                role: "model".into(),
                parts: vec![
                    Part::Thinking { thinking: "plan".into(), signature: Some("sig".into()) },
                    Part::FunctionCall {
                        name: "paint".into(),
                        args: json!({ "x": 1e21, "y": 0.1, "n": u64::MAX }),
                        id: Some("call_1".into()),
                        thought_signature: None,
                    },
                ],
            },
            Content {
                role: "function".into(),
                parts: vec![Part::FunctionResponse {
                    function_response: FunctionResponseData {
                        name: "paint".into(),
                        response: json!({ "ok": true, "left": null }),
                        inline_data: vec![InlineDataPart {
                            mime_type: "image/png".into(),
                            data: vec![1, 2],
                            uri: Some("file:///a.png".into()),
                            annotations: None,
                        }],
                        file_data: vec![FileDataPart {
                            mime_type: "image/png".into(),
                            file_uri: "gs://b/a.png".into(),
                            annotations: None,
                        }],
                    },
                    id: Some("call_1".into()),
                    annotations: None,
                }],
            },
            Content {
                role: "user".into(),
                parts: vec![
                    Part::EmbeddedResource {
                        resource: EmbeddedResource::Text(TextResourceContents::new(
                            "file:///n.txt",
                            Some("text/plain".into()),
                            "note",
                        )),
                    },
                    Part::EmbeddedResource {
                        resource: EmbeddedResource::Blob(
                            BlobResourceContents::new("file:///l.bin", None, Vec::new()).unwrap(),
                        ),
                    },
                    Part::FileData {
                        mime_type: "audio/wav".into(),
                        file_uri: "https://e.com/a.wav".into(),
                        annotations: Some(json!({ "k": 1 })),
                    },
                ],
            },
            Content {
                role: "model".into(),
                parts: vec![
                    Part::ServerToolCall { server_tool_call: json!({ "id": 1 }) },
                    Part::ServerToolResponse { server_tool_response: json!({ "ok": false }) },
                ],
            },
        ],
    );
    request.config = Some(GenerateContentConfig {
        temperature: Some(0.7),
        top_p: Some(1.0),
        max_output_tokens: Some(256),
        seed: Some(-7),
        stop_sequences: vec!["END".into()],
        effort: Some(Effort::High),
        response_schema: Some(json!({ "type": "object", "minimum": 0.25 })),
        extensions: [("openai".to_string(), json!({ "service_tier": "flex", "b": 2, "a": 1.0 }))]
            .into_iter()
            .collect(),
        ..Default::default()
    });
    request.tools.insert(
        "paint".into(),
        json!({ "description": "paints", "parameters": { "type": "object" } }),
    );
    request.tools.insert("erase".into(), json!({}));
    request.previous_response_id = Some("resp_1".into());
    request
}

/// Stored digests depend on these values: a change here needs a new prefix, not a new vector.
#[test]
fn the_v1_vectors_hold() {
    let hello = LlmRequest::new("gemini-4-hydrogen", vec![Content::new("user").with_text("hello")]);
    assert_eq!(
        Receipt::digest_request(&hello),
        "v1:sha256:7c6c1d6b59e56c63e7a40b0a7ca3ac1b868b8fa75e088cff98d1f2d6e806f86e"
    );
    assert_eq!(
        Receipt::digest_request(&every_kind()),
        "v1:sha256:c06c0dfd0668dee1990361ca7408f3efdd52c814662f254c3bdc4ab83a00988c"
    );
    assert_eq!(
        Receipt::digest_json(&json!({ "b": [true, null], "a": 1.0, "é": -0.0, "c": -12.5 })),
        "v1:sha256:00a021e35257b584093269a80d701133275e28553dc2f3ed194ed86355cc7b3f"
    );
    let decision = DecisionRequest::new("gemini-decision-2")
        .with_state(Part::text_part("The export button does nothing."))
        .with_state(Part::inline_data("image/png", vec![0x89, 0x50, 0x4e, 0x47]))
        .with_instruction(Part::text_part("Answer about the ticket."))
        .with_question(NamedQuestion::new("urgent", "Is it urgent?", QuestionKind::binary()));
    assert_eq!(
        decision.input_digest(),
        "v1:sha256:e87f6b9463c55df072ff7106583118c2524dee18222cc3de0d2627d33a2e003a"
    );
}

#[test]
fn a_number_digests_by_its_value() {
    let digest = |text: &str| Receipt::digest_json(&serde_json::from_str(text).unwrap());
    for (one, other) in [
        ("1", "1.0"),
        ("1", "1e0"),
        ("0", "-0.0"),
        ("0.1", "1e-1"),
        ("-3", "-3.000"),
        ("18446744073709551615", "18446744073709551615"),
        ("1e21", "1000000000000000000000"),
    ] {
        assert_eq!(digest(one), digest(other), "{one} and {other}");
    }
    for (one, other) in [
        ("1", "1.5"),
        ("1", "\"1\""),
        ("9007199254740993", "9007199254740992"),
        ("1.5", "\"0x3ff8000000000000\""),
        ("null", "\"null\""),
        ("0.1", "0.10000000000000002"),
    ] {
        assert_ne!(digest(one), digest(other), "{one} and {other}");
    }
}

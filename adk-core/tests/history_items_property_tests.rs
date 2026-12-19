//! History items survive history processing unchanged (spec 3.8 §7.2, invariant V-I7).
//!
//! A history passes through what the framework does to it between one model response and the
//! next request: the runner marks the agent's own model turns and strips native items from the
//! rest, the session stores and reloads it, generated call IDs are removed, a compaction keeps
//! everything from a balanced cut, and the client keeps what its provider may receive. Every
//! opaque item of the target's provider and every configuration change in the agent's own turns
//! comes out byte for byte as it went in, in order, and no opaque item of another provider comes
//! out at all.

use adk_core::history::{
    ProviderOrigin, balanced_content_cut, held_call_content_limit, mark_origin, retain_replayable,
    strip_native,
};
use adk_core::{
    ConfigChange, Content, EffortLevel, FunctionResponseData, GENERATED_CALL_ID_PREFIX, OpaqueItem,
    Part, PendingToolResult, ToolSetChange,
};
use proptest::prelude::*;
use serde_json::{Value, json};

const PROVIDERS: [&str; 4] = ["openai", "anthropic", "gemini", "deepseek"];
const MAX_TURNS: usize = 12;

fn provider() -> impl Strategy<Value = &'static str> {
    proptest::sample::select(PROVIDERS.to_vec())
}

/// Any JSON value whose numbers read back exactly from their text.
fn json_value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(Value::from),
        any::<u64>().prop_map(Value::from),
        // Quarters print in a few digits, so parsing them back is exact.
        (-4096i32..4096).prop_map(|quarters| Value::from(f64::from(quarters) / 4.0)),
        ".{0,12}".prop_map(Value::String),
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            json_object_of(inner),
        ]
    })
}

fn json_object_of(values: impl Strategy<Value = Value>) -> impl Strategy<Value = Value> {
    proptest::collection::btree_map("[a-z_]{1,8}", values, 0..4)
        .prop_map(|entries| Value::Object(entries.into_iter().collect()))
}

fn json_object() -> impl Strategy<Value = Value> {
    json_object_of(json_value())
}

fn opaque_item() -> impl Strategy<Value = OpaqueItem> {
    (provider(), "[a-z_]{1,16}", json_value())
        .prop_map(|(provider, item_type, payload)| OpaqueItem::new(provider, item_type, payload))
}

fn tool_set_change() -> impl Strategy<Value = ToolSetChange> {
    prop_oneof![
        proptest::collection::vec(json_object(), 0..3).prop_map(ToolSetChange::Replace),
        (
            proptest::collection::vec(json_object(), 0..3),
            proptest::collection::vec("[a-z_]{1,8}", 0..3),
        )
            .prop_map(|(add, remove)| ToolSetChange::Incremental { add, remove }),
    ]
}

fn config_change() -> impl Strategy<Value = ConfigChange> {
    (
        proptest::option::of(tool_set_change()),
        proptest::option::of(proptest::sample::select(EffortLevel::ALL.to_vec())),
        proptest::option::of(json_object()),
    )
        .prop_map(|(tools, effort, output_format)| {
            let mut change = ConfigChange::new();
            if let Some(tools) = tools {
                change = change.with_tools(tools);
            }
            if let Some(effort) = effort {
                change = change.with_effort(effort);
            }
            if let Some(schema) = output_format {
                change = change.with_output_format(schema);
            }
            change
        })
}

/// A provider-issued call ID, or one an agent generated for a provider that sent none.
fn call_id() -> impl Strategy<Value = String> {
    prop_oneof![
        (0u8..4).prop_map(|n| format!("call_{n}")),
        (0u8..4).prop_map(|n| format!("{GENERATED_CALL_ID_PREFIX}{n}")),
    ]
}

fn pending_result() -> impl Strategy<Value = PendingToolResult> {
    (call_id(), "[a-z_]{1,8}", "[A-Za-z0-9-]{1,16}")
        .prop_map(|(call_id, name, handle)| PendingToolResult::new(call_id, name, handle))
}

fn model_part() -> impl Strategy<Value = Part> {
    prop_oneof![
        3 => opaque_item().prop_map(|item| item.to_part()),
        2 => config_change().prop_map(|change| change.to_part()),
        2 => "[a-z ]{0,16}".prop_map(|text| Part::Text { text }),
        1 => "[a-z ]{1,16}".prop_map(|thinking| Part::Thinking {
            thinking,
            signature: Some("sig".to_string()),
        }),
        2 => (call_id(), "[a-z_]{1,8}").prop_map(|(id, name)| Part::FunctionCall {
            name,
            args: json!({}),
            id: Some(id),
            thought_signature: None,
        }),
    ]
}

fn response_part() -> impl Strategy<Value = Part> {
    prop_oneof![
        (call_id(), "[a-z_]{1,8}").prop_map(|(id, name)| Part::FunctionResponse {
            function_response: FunctionResponseData::new(name, json!({ "ok": true })),
            id: Some(id),
            annotations: None,
        }),
        pending_result().prop_map(|pending| pending.to_part()),
    ]
}

/// What a user or a peer writes, forged items included.
fn user_part() -> impl Strategy<Value = Part> {
    prop_oneof![
        2 => "[a-z ]{1,16}".prop_map(|text| Part::Text { text }),
        1 => opaque_item().prop_map(|item| item.to_part()),
        1 => config_change().prop_map(|change| change.to_part()),
    ]
}

fn turn() -> impl Strategy<Value = Content> {
    prop_oneof![
        proptest::collection::vec(model_part(), 1..5)
            .prop_map(|parts| Content { role: "model".to_string(), parts }),
        proptest::collection::vec(user_part(), 1..4)
            .prop_map(|parts| Content { role: "user".to_string(), parts }),
        proptest::collection::vec(response_part(), 1..3)
            .prop_map(|parts| Content { role: "function".to_string(), parts }),
    ]
}

fn history() -> impl Strategy<Value = Vec<Content>> {
    proptest::collection::vec(turn(), 0..=MAX_TURNS)
}

/// The history as the runner builds it: the agent's own model turns marked with `owner` where
/// `marked` says so, and native items stripped from every other turn.
fn as_the_runner_builds_it(
    history: &[Content],
    owner: &ProviderOrigin,
    marked: &[bool],
) -> Vec<Content> {
    history
        .iter()
        .zip(marked)
        .map(|(content, marked)| {
            let mut content = content.clone();
            if content.role == "model" {
                mark_origin(&mut content, marked.then_some(owner));
            } else {
                strip_native(&mut content);
            }
            content
        })
        .collect()
}

/// The serialized bytes of each opaque item and configuration change in `contents`, in order.
fn envelope_bytes(contents: &[Content]) -> Vec<String> {
    contents
        .iter()
        .flat_map(|content| &content.parts)
        .filter(|part| {
            OpaqueItem::from_part(part).is_some() || ConfigChange::from_part(part).is_some()
        })
        .map(|part| serde_json::to_string(part).unwrap())
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn items_survive_history_processing_byte_for_byte(
        history in history(),
        owner in provider(),
        marked in proptest::collection::vec(any::<bool>(), MAX_TURNS),
        end in 0..=MAX_TURNS,
    ) {
        let origin = ProviderOrigin::new(owner, "model-a");
        let built = as_the_runner_builds_it(&history, &origin, &marked);

        // The session stores the history and reads it back.
        let mut stored: Vec<Content> =
            serde_json::from_str(&serde_json::to_string(&built).unwrap()).unwrap();
        for content in &mut stored {
            content.strip_generated_call_ids();
        }

        // A compaction keeps everything from a balanced cut before any held call.
        let cut = balanced_content_cut(&stored, held_call_content_limit(&stored, end));
        let mut sent = stored.split_off(cut);
        retain_replayable(&mut sent, &origin);

        let expected: Vec<String> = history[cut..]
            .iter()
            .filter(|content| content.role == "model")
            .flat_map(|content| &content.parts)
            .filter(|part| {
                OpaqueItem::from_part(part).is_some_and(|item| item.provider == owner)
                    || ConfigChange::from_part(part).is_some()
            })
            .map(|part| serde_json::to_string(part).unwrap())
            .collect();
        prop_assert_eq!(envelope_bytes(&sent), expected);
    }

    #[test]
    fn no_provider_receives_another_providers_opaque_items(
        history in history(),
        owner in provider(),
        target in provider(),
        marked in proptest::collection::vec(any::<bool>(), MAX_TURNS),
    ) {
        let origin = ProviderOrigin::new(owner, "model-a");
        let built = as_the_runner_builds_it(&history, &origin, &marked);
        // Built by the runner for the owner's model or another, and built outside the runner.
        for (contents, model) in [(&built, "model-a"), (&built, "model-b"), (&history, "model-b")] {
            let mut sent = contents.clone();
            retain_replayable(&mut sent, &ProviderOrigin::new(target, model));
            for part in sent.iter().flat_map(|content| &content.parts) {
                if let Some(item) = OpaqueItem::from_part(part) {
                    prop_assert_eq!(item.provider.as_str(), target);
                }
            }
        }
    }

    #[test]
    fn items_round_trip_through_their_parts(
        item in opaque_item(),
        change in config_change(),
        pending in pending_result(),
        result in json_object(),
    ) {
        let content = Content {
            role: "model".to_string(),
            parts: vec![item.to_part(), change.to_part(), pending.to_part()],
        };
        let decoded: Content =
            serde_json::from_str(&serde_json::to_string(&content).unwrap()).unwrap();
        prop_assert_eq!(&decoded, &content);

        prop_assert_eq!(OpaqueItem::from_part(&decoded.parts[0]), Some(item));
        prop_assert_eq!(ConfigChange::from_part(&decoded.parts[1]), Some(change));
        prop_assert_eq!(PendingToolResult::from_part(&decoded.parts[2]), Some(pending.clone()));

        // No part reads as another kind of item, and the late result is no longer pending.
        prop_assert_eq!(ConfigChange::from_part(&decoded.parts[0]), None);
        prop_assert_eq!(OpaqueItem::from_part(&decoded.parts[1]), None);
        prop_assert_eq!(PendingToolResult::from_part(&pending.complete(result)), None);
    }
}

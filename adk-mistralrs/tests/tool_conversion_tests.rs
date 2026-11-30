//! Property tests for the crate's tool conversions.
//!
//! - Converting ADK tool declarations with [`tools_to_mistralrs`] keeps every tool's name,
//!   description and parameter schema, in declaration order.
//! - A tool call whose arguments are a JSON object converts with [`tool_call_to_part`] to a
//!   function call with the same name, ID and arguments; any other arguments keep the call and
//!   mark it invalid.

use adk_core::{Part, ToolDeclarations, invalid_tool_arguments_reason};
use adk_mistralrs::convert::{tool_call_to_part, tools_to_mistralrs};
use mistralrs::{CalledFunction, ToolCallResponse, ToolCallType};
use proptest::prelude::*;
use serde_json::{Value, json};

fn arb_tool_name() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_]{0,30}"
}

fn arb_description() -> impl Strategy<Value = String> {
    "[A-Za-z0-9 .,]{0,80}"
}

fn arb_schema() -> impl Strategy<Value = Value> {
    prop::collection::btree_map(
        "[a-z][a-z_]{0,12}",
        prop_oneof![Just("string"), Just("number"), Just("integer"), Just("boolean")],
        0..5,
    )
    .prop_map(|properties| {
        let properties: serde_json::Map<String, Value> =
            properties.into_iter().map(|(name, kind)| (name, json!({ "type": kind }))).collect();
        json!({ "type": "object", "properties": properties })
    })
}

fn arb_arguments() -> impl Strategy<Value = Value> {
    prop::collection::btree_map(
        "[a-z][a-z_]{0,12}",
        prop_oneof![
            any::<i64>().prop_map(Value::from),
            "[a-zA-Z ]{0,20}".prop_map(Value::from),
            any::<bool>().prop_map(Value::from),
        ],
        0..5,
    )
    .prop_map(|fields| Value::Object(fields.into_iter().collect()))
}

fn tool_call(name: &str, id: &str, arguments: String) -> ToolCallResponse {
    ToolCallResponse {
        index: 0,
        id: id.to_string(),
        tp: ToolCallType::Function,
        function: CalledFunction { name: name.to_string(), arguments },
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    #[test]
    fn declarations_keep_name_description_schema_and_order(
        tools in prop::collection::btree_map(arb_tool_name(), (arb_description(), arb_schema()), 1..6)
    ) {
        let declarations = ToolDeclarations::from_iter(tools.iter().map(|(name, (description, schema))| {
            (name.clone(), json!({ "description": description, "parameters": schema }))
        }));

        let converted = tools_to_mistralrs(&declarations).unwrap();

        let expected: Vec<Value> = tools
            .iter()
            .map(|(name, (description, schema))| json!({
                "type": "function",
                "function": { "name": name, "description": description, "parameters": schema },
            }))
            .collect();
        let actual: Vec<Value> = converted.iter().map(|tool| serde_json::to_value(tool).unwrap()).collect();
        prop_assert_eq!(actual, expected);
    }

    #[test]
    fn object_arguments_round_trip_with_the_call_id(
        name in arb_tool_name(),
        id in "call-[a-f0-9]{8}",
        arguments in arb_arguments(),
    ) {
        let part = tool_call_to_part(&tool_call(&name, &id, arguments.to_string()));
        prop_assert_eq!(
            part,
            Part::FunctionCall { name, args: arguments, id: Some(id), thought_signature: None }
        );
    }

    #[test]
    fn truncated_arguments_keep_the_call_marked_invalid(
        name in arb_tool_name(),
        arguments in arb_arguments().prop_filter("needs a field to truncate", |args| {
            args.as_object().is_some_and(|fields| !fields.is_empty())
        }),
    ) {
        let encoded = arguments.to_string();
        let truncated = encoded[..encoded.len() - 1].to_string();
        let Part::FunctionCall { name: converted, args, id, .. } =
            tool_call_to_part(&tool_call(&name, "call-1", truncated))
        else {
            return Err(TestCaseError::fail("expected a function call"));
        };
        prop_assert_eq!((converted, id), (name, Some("call-1".to_string())));
        prop_assert!(invalid_tool_arguments_reason(&args).is_some());
    }
}

//! DeepSeek discovery: `list_models` and `balance` read DeepSeek's answers, and the catalog
//! matches a recorded `/models` answer.
//!
//! `fixtures/deepseek/models.json` holds the values DeepSeek's `list-models` reference and
//! pricing page document for each model; when DeepSeek changes a model, refresh the fixture
//! from a live `/models` call and let this test name the catalog rows to update.
#![cfg(feature = "deepseek")]

use adk_core::EffortLevel;
use adk_model::catalog::{capabilities, lookup_model};
use adk_model::deepseek::{DeepSeekClient, DeepSeekConfig, DeepSeekModelInfo};
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn recorded_models() -> Value {
    serde_json::from_str(include_str!("fixtures/deepseek/models.json")).unwrap()
}

fn client(server: &MockServer) -> DeepSeekClient {
    DeepSeekClient::new(DeepSeekConfig::v4_flash("sk-key").with_base_url(server.uri())).unwrap()
}

async fn listed() -> Vec<DeepSeekModelInfo> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .and(header("authorization", "Bearer sk-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(recorded_models()))
        .mount(&server)
        .await;
    client(&server).list_models().await.unwrap()
}

#[tokio::test]
async fn list_models_reads_limits_modalities_and_effort() {
    let models = listed().await;
    let flash = &models[0];
    assert_eq!(
        (flash.id.as_str(), flash.context_window, flash.max_output_tokens),
        ("deepseek-flash", Some(1_048_576), Some(393_216))
    );
    assert_eq!(flash.input_modalities, ["text", "image"]);
    let effort = flash.effort.as_ref().unwrap();
    assert_eq!(
        (effort.supported_levels.as_slice(), effort.default_level.as_deref()),
        (["low", "high", "max"].map(String::from).as_slice(), Some("high"))
    );
    let messages =
        flash.api_capabilities.as_ref().and_then(|api| api.anthropic_messages.as_ref()).unwrap();
    assert_eq!(
        (messages.system_prompt_update.as_deref(), messages.tool_update.as_deref()),
        (Some("in-history"), Some("addition-only"))
    );
    assert_eq!(models[1].input_modalities, ["text"]);
}

/// Every served model is catalogued, and its capability row carries the served limits,
/// effort levels and default.
#[tokio::test]
async fn the_catalog_matches_the_recorded_models() {
    for model in listed().await {
        let id = model.id.as_str();
        assert!(lookup_model("deepseek", id).is_some(), "{id} has no catalog row");
        let row =
            capabilities("deepseek", id).unwrap_or_else(|| panic!("{id} has no capability row"));
        assert_eq!(row.context_window_tokens, model.context_window, "{id} context window");
        assert_eq!(row.max_output_tokens, model.max_output_tokens, "{id} output cap");

        let effort = model.effort.unwrap();
        let parse = |level: &str| serde_json::from_value::<EffortLevel>(json!(level)).unwrap();
        let served: Vec<EffortLevel> =
            effort.supported_levels.iter().map(|level| parse(level)).collect();
        // `none` is thinking turned off, which `/models` does not list as a level.
        let catalogued: Vec<EffortLevel> =
            row.effort_levels.iter().copied().filter(|level| *level != EffortLevel::None).collect();
        assert_eq!(catalogued, served, "{id} effort levels");
        assert_eq!(row.default_effort, effort.default_level.as_deref().map(parse), "{id} default");
    }
}

#[tokio::test]
async fn balance_reads_amounts_sent_as_strings_or_numbers() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user/balance"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "is_available": true,
            "balance_infos": [
                {"currency": "CNY", "total_balance": "110.00", "granted_balance": "10.00",
                    "topped_up_balance": "100.00"},
                {"currency": "USD", "total_balance": 5.5, "granted_balance": 0,
                    "topped_up_balance": 5.5}
            ]
        })))
        .mount(&server)
        .await;

    let balance = client(&server).balance().await.unwrap();
    assert!(balance.is_available);
    let amounts: Vec<[&str; 4]> = balance
        .balance_infos
        .iter()
        .map(|info| {
            [
                info.currency.as_str(),
                info.total_balance.as_str(),
                info.granted_balance.as_str(),
                info.topped_up_balance.as_str(),
            ]
        })
        .collect();
    assert_eq!(amounts, [["CNY", "110.00", "10.00", "100.00"], ["USD", "5.5", "0", "5.5"]]);
}

#[tokio::test]
async fn a_rejected_balance_call_is_an_api_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user/balance"))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_json(json!({"error": {"message": "Authentication Fails"}})),
        )
        .mount(&server)
        .await;
    let error = client(&server).balance().await.unwrap_err();
    assert_eq!(
        (error.code, error.details.upstream_status_code),
        ("model.deepseek.api_error", Some(401))
    );
}

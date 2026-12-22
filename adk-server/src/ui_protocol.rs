//! UI protocol constants, capability specs, and normalization.
//!
//! These were originally in `adk-ui` but are inlined here so `adk-server`
//! can be published independently without a UI-toolkit dependency.

use serde::Serialize;

/// Runtime protocol profile of a client that names none.
///
/// The profile is deprecated ([`ADK_UI_LEGACY_DEPRECATION`]) and stays the default throughout 3.x,
/// because a client that names nothing reads its bare event stream.
pub const UI_DEFAULT_PROTOCOL: &str = "adk_ui";

/// Tool envelope version used by protocol-aware legacy tool responses.
pub const TOOL_ENVELOPE_VERSION: &str = "1.0";

/// Supported runtime protocol profile values.
pub const SUPPORTED_UI_PROTOCOLS: &[&str] = &["adk_ui", "a2ui", "ag_ui", "mcp_apps"];

/// Planned deprecation metadata for runtime/profile consumers.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiProtocolDeprecationSpec {
    pub stage: &'static str,
    pub announced_on: &'static str,
    /// The day the profile stops being served, as `YYYY-MM-DD`; `None` while no day is set, with
    /// the release that removes it named in `note`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sunset_target_on: Option<&'static str>,
    pub replacement_protocols: &'static [&'static str],
    /// The release that removes the profile, why, and what a client names instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
}

/// Implementation maturity for protocol support exposed to clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UiProtocolImplementationTier {
    Legacy,
    NativeSubset,
    HybridSubset,
    CompatibilitySubset,
}

/// Upstream specification track referenced by the runtime capability signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UiProtocolSpecTrack {
    Internal,
    Stable,
    Draft,
}

/// Static capability contract for each supported UI protocol.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiProtocolCapabilitySpec {
    pub protocol: &'static str,
    pub versions: &'static [&'static str],
    pub implementation_tier: UiProtocolImplementationTier,
    pub spec_track: UiProtocolSpecTrack,
    pub summary: &'static str,
    pub features: &'static [&'static str],
    pub limitations: &'static [&'static str],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deprecation: Option<&'static UiProtocolDeprecationSpec>,
}

/// Deprecation of the `adk_ui` profile: served throughout 3.x and removed in ADK-Rust 4.0.
///
/// It has no sunset day: removing the profile, or the default, breaks every client that names no
/// protocol, which only a major release does.
pub const ADK_UI_LEGACY_DEPRECATION: UiProtocolDeprecationSpec = UiProtocolDeprecationSpec {
    stage: "planned",
    announced_on: "2026-02-07",
    sunset_target_on: None,
    replacement_protocols: &["a2ui", "ag_ui", "mcp_apps"],
    note: Some(
        "Served throughout 3.x and removed in ADK-Rust 4.0, because removing it breaks clients \
         that name no protocol. Name one in the x-adk-ui-protocol header or the uiProtocol \
         field: ag_ui, with uiTransport protocol_native for AG-UI's own events; a2ui for A2UI \
         surfaces; mcp_apps for MCP Apps hosts.",
    ),
};

pub const UI_PROTOCOL_CAPABILITIES: &[UiProtocolCapabilitySpec] = &[
    UiProtocolCapabilitySpec {
        protocol: "adk_ui",
        versions: &["1.0"],
        implementation_tier: UiProtocolImplementationTier::Legacy,
        spec_track: UiProtocolSpecTrack::Internal,
        summary: "Legacy internal runtime profile retained for backward compatibility during migration.",
        features: &["legacy_components", "theme", "events"],
        limitations: &[
            "Deprecated for new integrations.",
            "Does not represent a standard external protocol contract.",
        ],
        deprecation: Some(&ADK_UI_LEGACY_DEPRECATION),
    },
    UiProtocolCapabilitySpec {
        protocol: "a2ui",
        versions: &["0.9"],
        implementation_tier: UiProtocolImplementationTier::HybridSubset,
        spec_track: UiProtocolSpecTrack::Draft,
        summary: "A2UI-aligned JSONL surface output through protocol-aware UI tools and tool envelopes.",
        features: &["jsonl", "createSurface", "updateComponents", "updateDataModel"],
        limitations: &[
            "The runtime stream is still the generic ADK event envelope rather than a dedicated A2UI transport.",
            "The advertised shape is aligned to the draft v0.9 specification and should be treated as draft-compatible support.",
        ],
        deprecation: None,
    },
    UiProtocolCapabilitySpec {
        protocol: "ag_ui",
        versions: &["0.1", "1.0"],
        implementation_tier: UiProtocolImplementationTier::HybridSubset,
        spec_track: UiProtocolSpecTrack::Stable,
        summary: "Hybrid AG-UI subset with additive protocol-native runtime transport, dual-path AG-UI run input support, and compatibility wrappers for existing SSE consumers.",
        features: &[
            "run_lifecycle",
            "custom_events",
            "event_stream",
            "native_runtime_transport",
            "native_run_input_subset",
            "state_snapshot",
            "messages_snapshot",
            "stable_text_events",
            "stable_tool_events",
            // Spec 3.3 §10 S2: held calls end the run as `tool_call` interrupts (AG-UI 1.0
            // lifecycle). `interrupt_resume` is added by a server that can decide them.
            "tool_call_interrupts",
            // A client that sends `protocolVersion: "1.0"` gets AG-UI 1.0's run shape: a
            // success outcome, snapshots before an interrupt, server-executed tool calls
            // marked, strict event fields, and resumes that answer every open interrupt.
            "protocol_version_negotiation",
        ],
        limitations: &[
            "Protocol-native AG-UI transport is opt-in and currently scoped to `adk-server`; the default runtime stream remains the generic ADK wrapper for compatibility.",
            "The framework translates generic ADK runtime events into the stable AG-UI subset at the server boundary, but it does not yet emit the full activity, reasoning, or agent-native AG-UI event families end-to-end from `adk-agent`.",
            "Held calls end a run as `tool_call` interrupts only on the protocol-native transport. Interrupts are answered with `resume` (feature `interrupt_resume`) only on a server with an approval service and a request-context extractor; elsewhere an interrupt has no `responseSchema` and is decided where the call is held.",
        ],
        deprecation: None,
    },
    UiProtocolCapabilitySpec {
        protocol: "mcp_apps",
        versions: &["sep-1865"],
        implementation_tier: UiProtocolImplementationTier::CompatibilitySubset,
        spec_track: UiProtocolSpecTrack::Stable,
        summary: "Compatibility-oriented MCP Apps profile with a ui:// resource registry, additive initialize/message/model-context bridge endpoints, and HTML/resource adapters.",
        features: &[
            "ui_resource_uri",
            "tool_meta",
            "html_resource",
            "initialize_bridge_endpoint",
            "message_bridge_endpoint",
            "update_model_context_bridge_endpoint",
            "notification_poll_endpoint",
            "jsonrpc_bridge_envelope",
            "runtime_bridge_request_fields",
            "initialized_notification",
            "resource_list_changed_notification",
            "tool_list_changed_notification",
        ],
        limitations: &[
            "The framework now exposes additive HTTP helpers plus notification polling for initialize, message, update-model-context, initialized, and list-changed host flows, but it does not yet provide a full browser postMessage transport.",
            "Current MCP Apps support is still adapter-driven, and bridge session state remains in-memory rather than durably coupled to the runtime/session lifecycle.",
        ],
        deprecation: None,
    },
];

/// The `ag_ui` feature a server lists when it answers interrupts with `resume`
/// (spec 3.3 §10 S2): it has an approval service and authenticates callers.
pub(crate) const AG_UI_RESUME_FEATURE: &str = "interrupt_resume";

/// The `ag_ui` feature a server lists when its AG-UI extension sends agent-drawn surfaces as
/// `a2ui-surface` activities (spec 3.3 §6.1 `genui`); only a server with that extension wired
/// lists it.
pub const AG_UI_A2UI_ACTIVITY_FEATURE: &str = "a2ui_activity";

/// The `activityType` of an agent-drawn surface in an AG-UI `ACTIVITY_SNAPSHOT` (spec 3.3
/// §6.1 `genui`): a community convention, not part of the AG-UI specification.
pub const A2UI_SURFACE_ACTIVITY_TYPE: &str = "a2ui-surface";

/// Normalize runtime UI profile aliases to canonical values.
pub fn normalize_runtime_ui_protocol(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "adk_ui" => Some("adk_ui"),
        "a2ui" => Some("a2ui"),
        "ag_ui" | "ag-ui" => Some("ag_ui"),
        "mcp_apps" | "mcp-apps" => Some("mcp_apps"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_runtime_protocol_accepts_aliases() {
        assert_eq!(normalize_runtime_ui_protocol("adk_ui"), Some("adk_ui"));
        assert_eq!(normalize_runtime_ui_protocol("A2UI"), Some("a2ui"));
        assert_eq!(normalize_runtime_ui_protocol("ag-ui"), Some("ag_ui"));
        assert_eq!(normalize_runtime_ui_protocol("mcp-apps"), Some("mcp_apps"));
        assert_eq!(normalize_runtime_ui_protocol("unknown"), None);
    }

    #[test]
    fn capability_specs_cover_supported_protocols() {
        let protocols: Vec<&str> =
            UI_PROTOCOL_CAPABILITIES.iter().map(|spec| spec.protocol).collect();
        assert_eq!(protocols, SUPPORTED_UI_PROTOCOLS);
    }

    #[test]
    fn capability_specs_include_versions() {
        for spec in UI_PROTOCOL_CAPABILITIES {
            assert!(!spec.versions.is_empty(), "missing versions for {}", spec.protocol);
            assert!(!spec.features.is_empty(), "missing features for {}", spec.protocol);
            assert!(!spec.summary.trim().is_empty(), "missing summary for {}", spec.protocol);
            assert!(!spec.limitations.is_empty(), "missing limitations for {}", spec.protocol);
        }
    }

    #[test]
    fn legacy_profile_has_deprecation_metadata() {
        let legacy = UI_PROTOCOL_CAPABILITIES
            .iter()
            .find(|spec| spec.protocol == "adk_ui")
            .expect("adk_ui capability");
        let deprecation = legacy.deprecation.expect("adk_ui deprecation metadata");
        assert_eq!(deprecation.announced_on, "2026-02-07");
        // 3.x keeps serving the profile, so no day is announced; the note names the release that
        // removes it and what to name instead.
        assert_eq!(deprecation.sunset_target_on, None);
        let note = deprecation.note.expect("adk_ui deprecation note");
        assert!(note.contains("removed in ADK-Rust 4.0"), "{note}");
        assert!(note.contains("x-adk-ui-protocol") && note.contains("uiProtocol"), "{note}");
        for protocol in deprecation.replacement_protocols {
            assert!(note.contains(protocol), "{note}");
        }
    }

    #[test]
    fn capability_specs_capture_support_boundaries() {
        let a2ui = UI_PROTOCOL_CAPABILITIES
            .iter()
            .find(|spec| spec.protocol == "a2ui")
            .expect("a2ui capability");
        assert_eq!(a2ui.implementation_tier, UiProtocolImplementationTier::HybridSubset);
        assert_eq!(a2ui.spec_track, UiProtocolSpecTrack::Draft);

        let ag_ui = UI_PROTOCOL_CAPABILITIES
            .iter()
            .find(|spec| spec.protocol == "ag_ui")
            .expect("ag_ui capability");
        assert_eq!(ag_ui.implementation_tier, UiProtocolImplementationTier::HybridSubset);
        assert_eq!(ag_ui.spec_track, UiProtocolSpecTrack::Stable);

        let mcp_apps = UI_PROTOCOL_CAPABILITIES
            .iter()
            .find(|spec| spec.protocol == "mcp_apps")
            .expect("mcp_apps capability");
        assert_eq!(mcp_apps.implementation_tier, UiProtocolImplementationTier::CompatibilitySubset);
        assert_eq!(mcp_apps.spec_track, UiProtocolSpecTrack::Stable);
    }

    #[test]
    fn capability_specs_serialize_support_metadata_in_camel_case() {
        let value = serde_json::to_value(UI_PROTOCOL_CAPABILITIES).expect("serialize capabilities");
        let protocols = value.as_array().expect("capabilities array");
        let ag_ui =
            protocols.iter().find(|spec| spec["protocol"] == "ag_ui").expect("ag_ui capability");

        assert_eq!(ag_ui["implementationTier"], "hybrid_subset");
        assert_eq!(ag_ui["specTrack"], "stable");
        assert!(ag_ui["summary"].as_str().is_some());
        assert!(ag_ui["limitations"].as_array().is_some_and(|limitations| !limitations.is_empty()));
    }
}

//! `RequestOptions` round-trips through `GenerateContentConfig::extensions` (spec 3.8 §7.2).
//!
//! Any set of neutral options written with `apply` reads back equal through `from_config`,
//! also after the config is serialized, and leaves every other extension namespace as it was.

use adk_core::{
    CachePolicy, CacheTtl, CompactionPolicy, EffortLevel, EffortPolicy, EndUser,
    GenerateContentConfig, LlmRequest, RequestOptions, ServiceTier, ToolChoice,
};
use proptest::prelude::*;
use serde_json::{Value, json};

fn effort_level() -> impl Strategy<Value = EffortLevel> {
    proptest::sample::select(EffortLevel::ALL.to_vec())
}

fn tool_choice() -> impl Strategy<Value = ToolChoice> {
    prop_oneof![
        Just(ToolChoice::Auto),
        Just(ToolChoice::None),
        Just(ToolChoice::Required),
        proptest::collection::vec("[a-z_]{1,12}", 0..4).prop_map(ToolChoice::Only),
    ]
}

fn service_tier() -> impl Strategy<Value = ServiceTier> {
    proptest::sample::select(vec![
        ServiceTier::Auto,
        ServiceTier::Standard,
        ServiceTier::Priority,
        ServiceTier::Ultrafast,
        ServiceTier::Flex,
        ServiceTier::Batch,
        ServiceTier::Scale,
    ])
}

fn cache_policy() -> impl Strategy<Value = CachePolicy> {
    (
        proptest::option::of(".{0,16}"),
        proptest::option::of(prop_oneof![Just(CacheTtl::Short), Just(CacheTtl::Long)]),
        proptest::collection::vec(0usize..64, 0..4),
        any::<bool>(),
    )
        .prop_map(|(key, ttl, breakpoints, diagnostics)| {
            let mut cache = CachePolicy::new();
            if let Some(key) = key {
                cache = cache.with_key(key);
            }
            if let Some(ttl) = ttl {
                cache = cache.with_ttl(ttl);
            }
            for index in breakpoints {
                cache = cache.with_breakpoint(index);
            }
            if diagnostics {
                cache = cache.with_diagnostics();
            }
            cache
        })
}

fn end_user() -> impl Strategy<Value = EndUser> {
    prop_oneof![
        (proptest::collection::vec(any::<u8>(), 0..32), ".{0,24}")
            .prop_map(|(salt, user_id)| EndUser::hashed(&salt, &user_id)),
        ".{0,24}".prop_map(EndUser::opaque),
    ]
}

fn compaction_policy() -> impl Strategy<Value = CompactionPolicy> {
    prop_oneof![
        proptest::option::of(any::<u64>())
            .prop_map(|threshold_tokens| CompactionPolicy::Auto { threshold_tokens }),
        Just(CompactionPolicy::OnDemand),
        Just(CompactionPolicy::Standalone),
    ]
}

prop_compose! {
    fn request_options()(
        effort in proptest::option::of(effort_level()),
        refuse in any::<bool>(),
        tool_choice in proptest::option::of(tool_choice()),
        service_tier in proptest::option::of(service_tier()),
        cache in proptest::option::of(cache_policy()),
        end_user in proptest::option::of(end_user()),
        compaction in proptest::option::of(compaction_policy()),
        model in proptest::option::of("[a-z0-9.-]{1,24}"),
    ) -> RequestOptions {
        let mut options = RequestOptions::new();
        if let Some(effort) = effort {
            options = options.with_effort(effort);
        }
        if refuse {
            options = options.with_effort_policy(EffortPolicy::Refuse);
        }
        if let Some(choice) = tool_choice {
            options = options.with_tool_choice(choice);
        }
        if let Some(tier) = service_tier {
            options = options.with_service_tier(tier);
        }
        if let Some(cache) = cache {
            options = options.with_cache(cache);
        }
        if let Some(end_user) = end_user {
            options = options.with_end_user(end_user);
        }
        if let Some(compaction) = compaction {
            options = options.with_compaction(compaction);
        }
        if let Some(model) = model {
            options = options.with_model(model);
        }
        options
    }
}

/// Extension entries of other namespaces, which `apply` never touches.
fn other_extensions() -> impl Strategy<Value = serde_json::Map<String, Value>> {
    proptest::collection::btree_map(
        prop_oneof![Just("openai"), Just("gemini"), Just("anthropic"), Just("deepseek")],
        prop_oneof![Just(json!({ "service_tier": "flex" })), Just(json!({ "x": [1, 2] }))],
        0..4,
    )
    .prop_map(|entries| {
        entries.into_iter().map(|(namespace, entry)| (namespace.to_string(), entry)).collect()
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn options_round_trip_through_extensions(
        options in request_options(),
        others in other_extensions(),
        stale in request_options(),
    ) {
        let mut config = GenerateContentConfig { extensions: others.clone(), ..Default::default() };
        stale.apply(&mut config);
        options.clone().apply(&mut config);

        prop_assert_eq!(RequestOptions::from_config(&config).unwrap(), options.clone());
        for (namespace, entry) in &others {
            prop_assert_eq!(config.extensions.get(namespace), Some(entry));
        }
        prop_assert_eq!(
            config.extensions.contains_key(RequestOptions::NAMESPACE),
            options != RequestOptions::default()
        );

        let text = serde_json::to_string(&config).unwrap();
        let decoded: GenerateContentConfig = serde_json::from_str(&text).unwrap();
        prop_assert_eq!(RequestOptions::from_config(&decoded).unwrap(), options);
    }

    #[test]
    fn options_round_trip_through_a_request(options in request_options()) {
        let mut request = LlmRequest::new("gpt-6.2-sol", vec![]);
        options.clone().apply_to_request(&mut request);
        prop_assert_eq!(RequestOptions::from_request(&request).unwrap(), options);
    }
}

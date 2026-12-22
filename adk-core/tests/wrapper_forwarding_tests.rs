//! Every type that wraps an agent, a context, a tool, a toolset or a model answers every
//! defaulted method of the trait it implements.
//!
//! A defaulted method keeps an old implementation compiling, so a wrapper that forgets one
//! silently answers with the default: a guardrail is skipped, session state disappears, an
//! approval requirement is dropped. This test reads the workspace's sources, finds each
//! wrapper, and fails when one leaves out a method, so a new wrapper and a new method are
//! both caught. An omission that is right is listed in [`OMISSIONS`] with its reason.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use syn::visit::Visit;

/// A trait whose wrappers are checked.
struct Checked {
    name: &'static str,
    /// The `adk-core/src` file that defines it.
    file: &'static str,
    /// A type holding one of these, as `dyn _`, wraps an implementation of the trait.
    wraps: &'static [&'static str],
}

/// A wrapper of any context can hold any other, as a tool's context holds its agent's.
const CONTEXTS: &[&str] =
    &["ReadonlyContext", "CallbackContext", "InvocationContext", "ToolContext"];

const CHECKED: &[Checked] = &[
    Checked { name: "Agent", file: "agent.rs", wraps: &["Agent"] },
    Checked { name: "ReadonlyContext", file: "context.rs", wraps: CONTEXTS },
    Checked { name: "CallbackContext", file: "context.rs", wraps: CONTEXTS },
    Checked { name: "InvocationContext", file: "context.rs", wraps: CONTEXTS },
    Checked { name: "ToolContext", file: "tool.rs", wraps: CONTEXTS },
    Checked { name: "Tool", file: "tool.rs", wraps: &["Tool"] },
    Checked { name: "Toolset", file: "tool.rs", wraps: &["Toolset"] },
    Checked { name: "Llm", file: "model.rs", wraps: &["Llm"] },
];

/// Methods whose default only combines other methods of the same trait, so a wrapper that
/// forwards those answers right.
const DERIVED: &[(&str, &str)] = &[
    ("ReadonlyContext", "try_app_name"),
    ("ReadonlyContext", "try_user_id"),
    ("ReadonlyContext", "try_session_id"),
    ("ReadonlyContext", "try_invocation_id"),
    ("ReadonlyContext", "try_identity"),
    ("ReadonlyContext", "try_execution_identity"),
    ("ToolContext", "egress_policy"),
];

/// Methods a wrapper leaves to the default on purpose.
struct Omission {
    trait_name: &'static str,
    types: &'static [&'static str],
    /// The methods, or `*` for a type that wraps nothing in the sense of the trait.
    methods: &'static [&'static str],
    reason: &'static str,
}

const OMISSIONS: &[Omission] = &[
    Omission {
        trait_name: "Agent",
        types: &["HarnessAgent", "GovernedRoot", "Coordinator", "MemberAgent", "TeamMemberAgent"],
        methods: &["profile"],
        reason: "an A2A card would start to publish the inner agent's instructions and tools",
    },
    Omission {
        trait_name: "Agent",
        types: &["Coordinator", "MemberAgent", "TeamMemberAgent"],
        methods: &["transfer_targets_for", "strict_transfer_policy", "govern_transfer"],
        reason: "the runner asks its root agent, and the enclosing team decides its members' handoffs",
    },
    Omission {
        trait_name: "Agent",
        types: &["Coordinator", "TeamMemberAgent"],
        methods: &["topology"],
        reason: "the enclosing team describes its topology",
    },
    Omission {
        trait_name: "Agent",
        types: &["MemberAgent"],
        methods: &["allows_transfer_to_parent", "allows_transfer_to_peers"],
        reason: "a harness member runs only as a delegation and never transfers",
    },
    Omission {
        trait_name: "Agent",
        types: &["Perceiver"],
        methods: &[
            "interaction_mode",
            "supports_agent_transfer",
            "capabilities",
            "cancel_remote_task",
            "profile",
            "topology",
            "configure_run",
            "transfer_targets_for",
            "strict_transfer_policy",
            "govern_transfer",
            "allows_transfer_to_parent",
            "allows_transfer_to_peers",
        ],
        reason: "it answers as itself with or without its optional model",
    },
    Omission {
        trait_name: "Agent",
        types: &["VisionTeam"],
        methods: &["*"],
        reason: "it calls its roles' own methods and never runs them as agents",
    },
    Omission {
        trait_name: "Agent",
        types: &["SequentialAgent"],
        methods: &["*"],
        reason: "its sub-agents are the inner loop agent's, which the defaults walk",
    },
    Omission {
        trait_name: "CallbackContext",
        types: &["AgentToolInvocationContext", "GraphInvocationContext"],
        methods: &["tool_outcome", "tool_name", "tool_input"],
        reason: "a nested agent's callbacks see its own tool calls, not its caller's",
    },
    Omission {
        trait_name: "InvocationContext",
        types: &["AgentToolInvocationContext", "GraphInvocationContext"],
        methods: &["authoritative_transfer_targets", "steering_inbox"],
        reason: "a nested agent runs its own conversation: it takes no steering and its transfers \
                 stay in its own tree",
    },
    Omission {
        trait_name: "InvocationContext",
        types: &["AgentToolInvocationContext"],
        methods: &["requires_tool_confirmation"],
        reason: "its caller is a tool context, which carries no such rule",
    },
    Omission {
        trait_name: "ToolContext",
        types: &["CodeToolContext"],
        methods: &["emit_event", "emit_progress"],
        reason: "a script's calls report through the script's own result",
    },
    Omission {
        trait_name: "ToolContext",
        types: &["InvocationToolContext"],
        methods: &["idempotency_key", "confirmation_source", "agent_tool_names", "emit_progress"],
        reason: "it makes a call no model asked for, outside an agent's tool loop",
    },
    Omission {
        trait_name: "ToolContext",
        types: &["RealtimeToolContext"],
        methods: &["idempotency_key"],
        reason: "the default joins the run's identity and the provider's call ID, as the ledger does",
    },
    Omission {
        trait_name: "ToolContext",
        types: &["RealtimeToolContext"],
        methods: &["confirmation_source", "emit_event", "emit_progress"],
        reason: "the realtime loop reports no confirmation source, tool event or progress",
    },
    Omission {
        trait_name: "Tool",
        types: &["HarnessBashTool", "ContainerBashTool"],
        methods: &["*"],
        reason: "each is its own `bash` tool, and runs the wrapped one for a command on the host",
    },
    Omission {
        trait_name: "Tool",
        types: &["BypassBuiltinTool"],
        methods: &[
            "declaration",
            "enhanced_description",
            "is_long_running",
            "response_schema",
            "annotations",
            "origin",
            "required_scopes",
            "is_read_only",
            "effect",
            "effect_class",
            "call_intent",
            "requires_confirmation",
            "resource_lane",
            "is_concurrency_safe",
            "batch_group",
            "approval_evidence",
        ],
        reason: "it declares its own function, and `AgentTool` answers these with the defaults",
    },
    Omission {
        trait_name: "Tool",
        types: &["BypassBuiltinTool"],
        methods: &["egress"],
        reason: "its agent searches or fetches what the model asks for, so an egress policy refuses it",
    },
    Omission {
        trait_name: "Tool",
        types: &["DriverTool"],
        methods: &["is_long_running"],
        reason: "it waits for or parks the driver's call itself, so the call returns no pending answer",
    },
    Omission {
        trait_name: "Tool",
        types: &["CrossingTool"],
        methods: &["enhanced_description"],
        reason: "its description names the partition the call crosses into",
    },
    Omission {
        trait_name: "Tool",
        types: &["CapabilityProxy"],
        methods: &["declaration", "is_long_running"],
        reason: "a capability declares its name, description and schemas, and answers in the call",
    },
    Omission {
        trait_name: "Llm",
        types: &["MeteredLlm"],
        methods: &["generate_content_metered"],
        reason: "it meters each call against its own scope",
    },
    Omission {
        trait_name: "Llm",
        types: &["InstrumentedLlm"],
        methods: &["generate_content_metered"],
        reason: "the benchmark records one entry per call it makes",
    },
    Omission {
        trait_name: "Llm",
        types: &["MuseClient", "OpenAIClient", "AzureOpenAIClient"],
        methods: &["*"],
        reason: "a provider client answers for its own endpoint, not for the client it is built on",
    },
    Omission {
        trait_name: "Llm",
        types: &["OpenCodeClient"],
        methods: &[
            "generate_content_metered",
            "uses_interactions_api",
            "max_cost_micro_usd",
            "native_web_search",
            "native_compaction",
        ],
        reason: "OpenCode bills on its own terms, and its gateway does not document the upstream \
                 vendor's server-side features",
    },
    Omission {
        trait_name: "Llm",
        types: &["MistralRsMultiModel"],
        methods: &["*"],
        reason: "it picks one of its models per request, so no one of them answers for it",
    },
];

#[derive(Default)]
struct Sources {
    /// The type names in the fields of each struct, by crate, struct name and file. A
    /// `dyn Trait` is recorded as `dyn Trait`.
    fields: BTreeMap<(String, String, PathBuf), BTreeSet<String>>,
    impls: Vec<Implementation>,
}

struct Implementation {
    krate: String,
    file: PathBuf,
    trait_name: String,
    type_name: String,
    methods: BTreeSet<String>,
    /// For an agent: whether `sub_agents` lists a field, so the defaults that walk the
    /// sub-agents reach every agent it runs.
    lists_sub_agents: bool,
}

struct Reader<'a> {
    krate: &'a str,
    file: &'a Path,
    sources: &'a mut Sources,
}

fn is_test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && matches!(&attr.meta, syn::Meta::List(list)
                if list.tokens.to_string().split(|c: char| !c.is_alphanumeric()).any(|w| w == "test"))
    })
}

fn last_segment(path: &syn::Path) -> String {
    path.segments.last().map(|segment| segment.ident.to_string()).unwrap_or_default()
}

/// Collects the type names a field's type mentions.
#[derive(Default)]
struct TypeNames(BTreeSet<String>);

impl<'ast> Visit<'ast> for TypeNames {
    fn visit_type_trait_object(&mut self, object: &'ast syn::TypeTraitObject) {
        for bound in &object.bounds {
            if let syn::TypeParamBound::Trait(bound) = bound {
                self.0.insert(format!("dyn {}", last_segment(&bound.path)));
            }
        }
    }

    fn visit_type_path(&mut self, path: &'ast syn::TypePath) {
        self.0.insert(last_segment(&path.path));
        syn::visit::visit_type_path(self, path);
    }
}

impl<'ast> Visit<'ast> for Reader<'_> {
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        if !is_test_only(&module.attrs) {
            syn::visit::visit_item_mod(self, module);
        }
    }

    fn visit_item_fn(&mut self, function: &'ast syn::ItemFn) {
        if !is_test_only(&function.attrs) {
            syn::visit::visit_item_fn(self, function);
        }
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        let mut names = TypeNames::default();
        for field in &item.fields {
            names.visit_type(&field.ty);
        }
        // `struct Wrapper<L: Llm>` wraps the trait its parameter is bound by.
        for parameter in item.generics.type_params() {
            for bound in &parameter.bounds {
                if let syn::TypeParamBound::Trait(bound) = bound {
                    names.0.insert(format!("dyn {}", last_segment(&bound.path)));
                }
            }
        }
        let key = (self.krate.to_string(), item.ident.to_string(), self.file.to_path_buf());
        self.sources.fields.insert(key, names.0);
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if is_test_only(&item.attrs) {
            return;
        }
        let Some((_, path, _)) = &item.trait_ else { return };
        let syn::Type::Path(implementor) = item.self_ty.as_ref() else { return };
        let functions = item.items.iter().filter_map(|item| match item {
            syn::ImplItem::Fn(function) => Some(function),
            _ => None,
        });
        let mut methods = BTreeSet::new();
        let mut lists_sub_agents = false;
        for function in functions {
            let name = function.sig.ident.to_string();
            if name == "sub_agents" {
                // `&self.members`, and not `&[]` or `self.inner.sub_agents()`.
                lists_sub_agents = matches!(function.block.stmts.as_slice(),
                    [syn::Stmt::Expr(syn::Expr::Reference(reference), None)]
                        if matches!(reference.expr.as_ref(), syn::Expr::Field(_)));
            }
            methods.insert(name);
        }
        self.sources.impls.push(Implementation {
            krate: self.krate.to_string(),
            file: self.file.to_path_buf(),
            trait_name: last_segment(path),
            type_name: last_segment(&implementor.path),
            methods,
            lists_sub_agents,
        });
    }
}

fn read_sources(krate: &str, dir: &Path, root: &Path, sources: &mut Sources) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    entries.sort();
    for path in entries {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            read_sources(krate, &path, root, sources);
        } else if name.ends_with(".rs") && !name.contains("test") {
            let text = std::fs::read_to_string(&path).unwrap();
            // A crate's own proc-macro input or template is not Rust on its own.
            let Ok(file) = syn::parse_file(&text) else { continue };
            let relative = path.strip_prefix(root).unwrap();
            Reader { krate, file: relative, sources }.visit_file(&file);
        }
    }
}

/// The defaulted methods of `trait_name`, defined in `adk-core/src/{file}`.
fn defaulted_methods(core: &Path, trait_name: &str, file: &str) -> Vec<String> {
    let text = std::fs::read_to_string(core.join("src").join(file)).unwrap();
    let parsed = syn::parse_file(&text).unwrap();
    let definition = parsed
        .items
        .iter()
        .find_map(|item| match item {
            syn::Item::Trait(item) if item.ident == trait_name => Some(item),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{file} defines no trait {trait_name}"));
    definition
        .items
        .iter()
        .filter_map(|item| match item {
            syn::TraitItem::Fn(function) if function.default.is_some() => {
                Some(function.sig.ident.to_string())
            }
            _ => None,
        })
        .filter(|method| !DERIVED.contains(&(trait_name, method.as_str())))
        .collect()
}

#[test]
fn every_wrapper_answers_every_defaulted_method() {
    let core = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = core.parent().unwrap();
    // The published crate has no workspace around it.
    if !root.join("adk-agent/src").is_dir() {
        return;
    }
    let mut sources = Sources::default();
    let mut crates: Vec<_> = std::fs::read_dir(root).unwrap().map(|e| e.unwrap().path()).collect();
    crates.sort();
    for dir in crates.iter().filter(|dir| dir.join("Cargo.toml").is_file()) {
        let name = dir.file_name().unwrap().to_string_lossy();
        if dir.join("src").is_dir() {
            read_sources(&name, &dir.join("src"), root, &mut sources);
        }
    }

    let mut problems = Vec::new();
    let mut used = BTreeSet::new();
    let mut found: BTreeMap<&str, usize> = BTreeMap::new();
    for checked in CHECKED {
        let methods = defaulted_methods(core, checked.name, checked.file);
        // A concrete type that implements the trait can be the wrapped value too.
        let implementors: BTreeSet<&str> = sources
            .impls
            .iter()
            .filter(|implementation| checked.wraps.contains(&implementation.trait_name.as_str()))
            .map(|implementation| implementation.type_name.as_str())
            .collect();
        for implementation in &sources.impls {
            if implementation.trait_name != checked.name || implementation.lists_sub_agents {
                continue;
            }
            // A type defined beside its implementation, else any of its name in the crate.
            let (krate, name) = (&implementation.krate, &implementation.type_name);
            let key = (krate.clone(), name.clone(), implementation.file.clone());
            let fields = sources.fields.get(&key).or_else(|| {
                let mut named =
                    sources.fields.iter().filter(|((c, n, _), _)| (c, n) == (krate, name));
                named.next().map(|(_, fields)| fields)
            });
            let Some(fields) = fields else { continue };
            let wraps = fields.iter().any(|field| match field.strip_prefix("dyn ") {
                Some(name) => checked.wraps.contains(&name),
                None => implementors.contains(field.as_str()),
            });
            if !wraps {
                continue;
            }
            *found.entry(checked.name).or_default() += 1;
            for method in &methods {
                if implementation.methods.contains(method) {
                    continue;
                }
                let omission = OMISSIONS.iter().find_map(|omission| {
                    let of_type = omission.types.contains(&implementation.type_name.as_str());
                    let omitted = omission.methods.iter().find(|m| **m == method || **m == "*")?;
                    (omission.trait_name == checked.name && of_type).then_some(*omitted)
                });
                match omission {
                    Some(omitted) => {
                        used.insert((checked.name, implementation.type_name.as_str(), omitted));
                    }
                    None => problems.push(format!(
                        "{}: `impl {} for {}` leaves out `{method}`",
                        implementation.file.display(),
                        checked.name,
                        implementation.type_name,
                    )),
                }
            }
        }
    }
    for omission in OMISSIONS {
        for type_name in omission.types {
            for method in omission.methods {
                if !used.contains(&(omission.trait_name, *type_name, *method)) {
                    problems.push(format!(
                        "OMISSIONS lists `{method}` of `{}` for `{type_name}`, which does not leave \
                         it out ({})",
                        omission.trait_name, omission.reason
                    ));
                }
            }
        }
    }
    // A wrapper the reader stopped recognising would pass unchecked.
    for checked in CHECKED {
        assert!(found.contains_key(checked.name), "no wrapper of {} was found", checked.name);
    }
    assert!(
        problems.is_empty(),
        "{} wrapper methods fall back to the trait's default. Forward each to the wrapped value, \
         or list it in OMISSIONS with the reason:\n{}",
        problems.len(),
        problems.join("\n")
    );
}

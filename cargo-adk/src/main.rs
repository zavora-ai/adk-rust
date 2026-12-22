//! # cargo-adk
//!
//! Scaffolding, validation, and deployment tool for ADK-Rust agent projects.
//!
//! ```bash
//! cargo install cargo-adk
//!
//! cargo adk new my-agent                    # basic Gemini agent
//! cargo adk new my-agent --template rag     # RAG agent with vector search
//! cargo adk new my-agent --template tools   # agent with custom tools
//! cargo adk new my-agent --template api     # REST-deployable agent
//! cargo adk new my-agent --template openai  # OpenAI-powered agent
//! cargo adk new my-agent --with-yaml        # also generate YAML agent definition
//! cargo adk new my-agent --output-dir /tmp  # create at specific path
//! cargo adk new my-agent --json-output      # structured JSON output
//! cargo adk templates --json                # list templates as JSON
//! cargo adk validate --yaml agent.yaml      # validate agent definition
//! cargo adk deploy                          # deploy to platform
//! cargo adk deploy --stream-output          # deploy with JSON event streaming
//! cargo adk deploy --target container --plan  # render the Dockerfile, Compose and Kubernetes files
//! cargo adk deploy --target agent-engine --image IMAGE  # deploy to Agent Engine (feature gcp)
//! cargo adk deploy --target ecs-express --image IMAGE   # deploy to Amazon ECS Express Mode (feature aws)
//! cargo adk deploy --target azure-container-apps --image IMAGE  # deploy to Azure Container Apps (feature azure)
//! cargo adk eval tests/ --agent-cmd "target/release/my-agent --eval"  # run eval sets
//! cargo adk eval --ledger ledger.jsonl      # gate on drift in an exported activity ledger
//! ```

use clap::{Parser, Subcommand};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

use cargo_adk::codegen::{
    generate_pattern_readme, generate_project_with_registry, generate_readme,
};
use cargo_adk::composition::{DryRunFile, DryRunOutput, resolve_composition};
use cargo_adk::provider::get_provider_config;
use cargo_adk::registry::TemplateRegistry;

mod eval_cmd;
mod ledger_gate;

const ADK_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Parser)]
#[command(name = "cargo-adk", bin_name = "cargo", version)]
struct Cargo {
    #[command(subcommand)]
    command: CargoSubcommand,
}

#[derive(Subcommand)]
enum CargoSubcommand {
    /// ADK-Rust agent scaffolding and deployment
    #[command(version, display_name = "cargo-adk")]
    Adk(AdkCli),
}

#[derive(Parser)]
struct AdkCli {
    #[command(subcommand)]
    command: AdkCommand,
}

#[derive(Subcommand)]
enum AdkCommand {
    /// Create a new ADK agent project
    New {
        /// Project name (used for directory and crate name)
        name: String,

        /// Project template
        #[arg(short, long, default_value = "basic")]
        template: String,

        /// LLM provider to use, such as gemini, openai or anthropic; an unknown name lists
        /// every provider (defaults to the template's default provider, which is gemini for
        /// most templates)
        #[arg(short, long)]
        provider: Option<String>,

        /// Model ID to use (overrides provider default)
        #[arg(short, long)]
        model: Option<String>,

        /// Output directory (project created at <output-dir>/<name>/)
        #[arg(long)]
        output_dir: Option<PathBuf>,

        /// Never prompt for input; use defaults or fail with error
        #[arg(long)]
        non_interactive: bool,

        /// Emit structured JSON to stdout instead of human-readable text
        #[arg(long)]
        json_output: bool,

        /// Also generate a YAML agent definition alongside Rust source
        #[arg(long)]
        with_yaml: bool,

        /// Capability addons to include (repeatable)
        #[arg(long, action = clap::ArgAction::Append)]
        addon: Vec<String>,

        /// Directory of custom template manifests (*.toml) to include
        #[arg(long)]
        template_dir: Option<PathBuf>,

        /// Preview what would be generated without writing files
        #[arg(long)]
        dry_run: bool,
    },

    /// List available templates
    Templates {
        /// Output as JSON (name, description, provider, features)
        #[arg(long)]
        json: bool,

        /// Custom template directory to include
        #[arg(long)]
        template_dir: Option<PathBuf>,
    },

    /// List available capability addons
    Addons {
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },

    /// Build the agent project (cargo build --release)
    Build {
        /// Path to Cargo.toml (defaults to current directory)
        #[arg(long)]
        manifest_path: Option<PathBuf>,

        /// Build in debug mode instead of release
        #[arg(long)]
        debug: bool,
    },

    /// Validate an agent definition without building or deploying
    Validate {
        /// Path to a YAML agent definition file
        #[arg(long)]
        yaml: Option<PathBuf>,

        /// Path to a Rust source file to syntax-check
        #[arg(long)]
        rust: Option<PathBuf>,
    },

    /// Deploy the agent to the ADK platform, or to a deploy target with --target
    Deploy {
        /// Where to deploy: the ADK platform control plane, or a deploy target
        #[arg(long, value_enum, default_value_t = TargetName::Platform)]
        target: TargetName,

        /// Container image to deploy with --target (default: `[targets.<name>] image`)
        #[arg(long)]
        image: Option<String>,

        /// Deployment manifest
        #[arg(long, default_value = "adk-deploy.toml")]
        manifest: PathBuf,

        /// Write and print what --target would create, without deploying
        #[arg(long, conflicts_with_all = ["status", "destroy"])]
        plan: bool,

        /// Report the state of a deployment on --target
        #[arg(long, value_name = "DEPLOYMENT_ID", conflicts_with = "destroy")]
        status: Option<String>,

        /// Remove a deployment from --target
        #[arg(long, value_name = "DEPLOYMENT_ID")]
        destroy: Option<String>,

        /// Skip the health and authentication check of the deployed endpoint
        #[arg(long)]
        no_verify: bool,

        /// Target environment
        #[arg(long, default_value = "production")]
        environment: String,

        /// Auth token (or set ADK_DEPLOY_TOKEN env var)
        #[arg(long, env = "ADK_DEPLOY_TOKEN")]
        token: Option<String>,

        /// Server URL
        #[arg(long, default_value = "http://127.0.0.1:8090")]
        server: String,

        /// Skip the cargo build step (use existing binary)
        #[arg(long)]
        skip_build: bool,

        /// Validate everything without actually pushing (useful for CI)
        #[arg(long)]
        dry_run: bool,

        /// Scope the deployment to a specific workspace (multi-tenancy)
        #[arg(long)]
        workspace_id: Option<String>,

        /// Link the deployment to an existing agent record in the platform
        #[arg(long)]
        agent_id: Option<String>,

        /// Emit build/deploy progress as newline-delimited JSON events
        #[arg(long)]
        stream_output: bool,
    },

    /// Run eval sets against an agent binary and exit non-zero on any failure or regression
    ///
    /// `--agent-cmd` starts the agent under test, which reads one JSON request per line on
    /// stdin and writes one JSON response per line on stdout:
    /// request `{"case_id","turn","user_text","session_id"}`, response
    /// `{"text","tool_calls":[{"name","args"}]}` or `{"error"}`. Every turn of a case shares
    /// a session_id. Logs go to stderr. A turn that shows image fixtures adds
    /// `"images":[{"path","digest","mime_type"}]`, verified before the run; a tool call may
    /// add its `"response"`, which the vision criteria score.
    ///
    /// `--ledger <export.jsonl>` instead runs the ledger statistics over an exported activity
    /// ledger and exits non-zero on a meaningful deviation of its last day from the baseline.
    Eval {
        /// Path to a .test.json file, or a directory of them
        #[arg(required_unless_present = "ledger")]
        path: Option<PathBuf>,

        /// Shell command that starts the agent under test (run with `sh -c`, or `cmd /C` on
        /// Windows)
        #[arg(long, required_unless_present = "ledger")]
        agent_cmd: Option<String>,

        /// Exported activity ledger (JSONL, one row per line) to check for drift instead of
        /// running eval sets
        #[arg(
            long,
            value_name = "EXPORT.JSONL",
            conflicts_with_all = [
                "path", "agent_cmd", "criteria", "judge_model", "save_baseline",
                "check_regression", "baseline", "tolerance", "turn_timeout", "num_runs",
                "min_pass_rate", "judge_max_calls", "judge_max_cost_usd",
            ]
        )]
        ledger: Option<PathBuf>,

        /// Floor of one ledger dimension's deviation test, as DIMENSION=VALUE (repeatable;
        /// --ledger only)
        #[arg(long = "floor", value_name = "DIMENSION=VALUE", requires = "ledger")]
        floors: Vec<String>,

        /// EvaluationCriteria JSON file (default: tool_trajectory_score 1.0 and
        /// response_similarity 0.8)
        #[arg(long)]
        criteria: Option<PathBuf>,

        /// Model for LLM-judged criteria: gemini-* (GOOGLE_API_KEY), claude-*
        /// (ANTHROPIC_API_KEY), or gpt-*/o1/o3/o4 (OPENAI_API_KEY)
        #[arg(long)]
        judge_model: Option<String>,

        /// Save the scores of this run as the regression baseline
        #[arg(long)]
        save_baseline: bool,

        /// Compare against the saved baseline; a missing baseline is an error
        #[arg(long)]
        check_regression: bool,

        /// Baseline file (default: .eval-baseline.json in the eval set's directory)
        #[arg(long)]
        baseline: Option<PathBuf>,

        /// Largest score drop from the baseline that is not a regression
        #[arg(long, default_value = "0.05")]
        tolerance: f64,

        /// Report format
        #[arg(long, value_enum, default_value = "table")]
        format: eval_cmd::EvalFormat,

        /// Write the report to this file instead of stdout
        #[arg(long)]
        output: Option<PathBuf>,

        /// Seconds to wait for each agent response before failing the case
        #[arg(long, default_value = "300")]
        turn_timeout: u64,

        /// Run the eval set this many times and report each case's pass rate, score mean
        /// and variance, and flakiness
        #[arg(long, default_value = "1")]
        num_runs: usize,

        /// Fraction of runs, from 0.0 to 1.0, a case must pass (default: every run)
        #[arg(long, default_value = "1.0")]
        min_pass_rate: f64,

        /// Most --judge-model calls across every run; the evaluation stops when they are spent
        #[arg(long)]
        judge_max_calls: Option<u64>,

        /// Most --judge-model spend in US dollars across every run; the evaluation stops when
        /// it is spent
        #[arg(long)]
        judge_max_cost_usd: Option<f64>,
    },

    /// Run performance benchmarks against real LLM APIs
    Bench {
        /// LLM model identifier; defaults to the catalog's Gemini default
        #[arg(long, default_value = adk_model::catalog::GEMINI_DEFAULT)]
        model: String,

        /// Number of measurement iterations per workload
        #[arg(long, default_value = "5")]
        runs: usize,

        /// Agent concurrency level (1 = sequential)
        #[arg(long, default_value = "1")]
        concurrency: usize,

        /// Specific workload to run (name or file path; omit for all built-in)
        #[arg(long)]
        workload: Option<String>,

        /// Output format: "table" (default), "json", "markdown"
        #[arg(long, default_value = "table")]
        format: String,

        /// Output file path (omit for stdout)
        #[arg(long)]
        output: Option<PathBuf>,

        /// Save results as regression baseline
        #[arg(long)]
        save_baseline: bool,

        /// Check results against saved baseline for regressions
        #[arg(long)]
        check_regression: bool,

        /// Maximum allowed relative degradation (default 0.10 = 10%)
        #[arg(long, default_value = "0.10")]
        tolerance: f64,

        /// Warm-up iterations before measurement begins (discarded)
        #[arg(long, default_value = "3")]
        warmup: usize,

        /// Enable concurrency sweep mode (tests levels 1,2,4,8,16,32,64)
        #[arg(long)]
        sweep: bool,

        /// Path to external framework configuration JSON file
        #[arg(long)]
        external_config: Option<PathBuf>,

        /// Timeout in seconds for external framework runs
        #[arg(long, default_value = "300")]
        external_timeout: u64,

        /// Compute and display estimated cost without executing API calls
        #[arg(long)]
        dry_run: bool,

        /// Maximum allowed API cost in USD; abort if estimated exceeds limit
        #[arg(long)]
        max_cost_usd: Option<f64>,

        /// Skip interactive cost confirmation (auto-confirm when cost > $1.00)
        #[arg(long)]
        confirm_cost: bool,

        /// Enable experimental workloads (e.g., multi-agent delegation)
        #[arg(long)]
        experimental: bool,
    },
}

// ── JSON output types ───────────────────────────────────────────

#[derive(Serialize)]
struct NewProjectOutput {
    project_dir: String,
    template: String,
    provider: String,
    files_created: Vec<String>,
}

#[derive(Serialize)]
struct TemplateInfo {
    name: &'static str,
    description: &'static str,
    default_provider: &'static str,
    features: Vec<&'static str>,
}

#[derive(Serialize)]
struct ValidateOutput {
    valid: bool,
    warnings: Vec<String>,
    errors: Vec<String>,
}

#[derive(Serialize)]
struct DeployEvent {
    event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    timestamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    percent: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    environment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deployment_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
}

impl DeployEvent {
    fn new(event: &str) -> Self {
        Self {
            event: event.to_string(),
            timestamp: Some(chrono::Utc::now().to_rfc3339()),
            message: None,
            percent: None,
            duration_ms: None,
            environment: None,
            deployment_id: None,
            status: None,
        }
    }

    fn with_message(mut self, msg: &str) -> Self {
        self.message = Some(msg.to_string());
        self
    }

    fn emit(&self) {
        if let Ok(json) = serde_json::to_string(self) {
            println!("{json}");
        }
    }
}

// ── Main ────────────────────────────────────────────────────────

fn main() {
    let cli = Cargo::parse();
    let CargoSubcommand::Adk(adk) = cli.command;

    match adk.command {
        AdkCommand::New {
            name,
            template,
            provider,
            model,
            output_dir,
            non_interactive: _,
            json_output,
            with_yaml,
            addon,
            template_dir,
            dry_run,
        } => {
            let provider = provider
                .unwrap_or_else(|| default_provider_for(&template, template_dir.as_deref()));
            if let Err(e) = create_project(
                &name,
                &template,
                &provider,
                model.as_deref(),
                output_dir.as_deref(),
                json_output,
                with_yaml,
                &addon,
                template_dir.as_deref(),
                dry_run,
            ) {
                if json_output {
                    let err = serde_json::json!({"error": e});
                    eprintln!("{err}");
                } else {
                    eprintln!("Error: {e}");
                }
                std::process::exit(1);
            }
        }
        AdkCommand::Templates { json, template_dir } => {
            if json {
                print_templates_json(template_dir.as_deref());
            } else {
                print_templates(template_dir.as_deref());
            }
        }
        AdkCommand::Addons { json } => {
            print_addons(json);
        }
        AdkCommand::Build { manifest_path, debug } => {
            if let Err(e) = handle_build(manifest_path, debug) {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
        AdkCommand::Validate { yaml, rust } => {
            if let Err(e) = run_validate(yaml.as_deref(), rust.as_deref()) {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
        AdkCommand::Deploy {
            target,
            image,
            manifest,
            plan,
            status,
            destroy,
            no_verify,
            environment,
            token,
            server,
            skip_build,
            dry_run,
            workspace_id,
            agent_id,
            stream_output,
        } => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("failed to create tokio runtime");

            if target != TargetName::Platform {
                let action = match (plan, status, destroy) {
                    (true, _, _) => TargetAction::Plan,
                    (false, Some(id), _) => TargetAction::Status(id),
                    (false, None, Some(id)) => TargetAction::Destroy(id),
                    (false, None, None) => TargetAction::Deploy { verify: !no_verify },
                };
                if let Err(e) = rt.block_on(run_target(target, &manifest, image, action)) {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
                return;
            }
            if plan || status.is_some() || destroy.is_some() || image.is_some() {
                eprintln!(
                    "Error: --plan, --status, --destroy and --image apply to a deploy target; pass --target"
                );
                std::process::exit(2);
            }

            if let Err(e) = rt.block_on(run_deploy(
                manifest,
                environment,
                token,
                server,
                skip_build,
                dry_run,
                workspace_id,
                agent_id,
                stream_output,
            )) {
                if stream_output {
                    DeployEvent::new("error").with_message(&e).emit();
                } else {
                    eprintln!("Error: {e}");
                }
                std::process::exit(1);
            }
        }
        AdkCommand::Eval { ledger: Some(ledger), floors, format, output, .. } => {
            let options = ledger_gate::LedgerGateOptions { ledger, floors, format, output };
            match ledger_gate::run_ledger_gate(&options) {
                Ok(true) => {}
                Ok(false) => std::process::exit(1),
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            }
        }
        AdkCommand::Eval {
            path: Some(path),
            agent_cmd: Some(agent_cmd),
            criteria,
            judge_model,
            save_baseline,
            check_regression,
            baseline,
            tolerance,
            format,
            output,
            turn_timeout,
            num_runs,
            min_pass_rate,
            judge_max_calls,
            judge_max_cost_usd,
            ledger: None,
            floors: _,
        } => {
            let options = eval_cmd::EvalOptions {
                path,
                agent_cmd,
                criteria,
                judge_model,
                save_baseline,
                check_regression,
                baseline,
                tolerance,
                format,
                output,
                turn_timeout: std::time::Duration::from_secs(turn_timeout),
                num_runs,
                min_pass_rate,
                judge_max_calls,
                judge_max_cost_usd,
            };
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("failed to create tokio runtime");
            match rt.block_on(eval_cmd::run_eval(&options)) {
                Ok(true) => {}
                Ok(false) => std::process::exit(1),
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            }
        }
        // clap requires a path and --agent-cmd whenever --ledger is absent.
        AdkCommand::Eval { .. } => {
            eprintln!("Error: cargo adk eval needs a path and --agent-cmd, or --ledger");
            std::process::exit(2);
        }
        #[cfg(not(feature = "bench"))]
        AdkCommand::Bench { .. } => {
            eprintln!(
                "Error: cargo adk bench is not in this build; install it with `cargo install cargo-adk --features bench`"
            );
            std::process::exit(2);
        }
        #[cfg(feature = "bench")]
        AdkCommand::Bench {
            model,
            runs,
            concurrency,
            workload,
            format,
            output,
            save_baseline,
            check_regression,
            tolerance,
            warmup,
            sweep,
            external_config,
            external_timeout,
            dry_run,
            max_cost_usd,
            confirm_cost,
            experimental,
        } => {
            // Initialize tracing subscriber for bench (respects RUST_LOG env)
            tracing_subscriber::fmt()
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                        tracing_subscriber::EnvFilter::new(
                            "adk_bench=info,adk_runner=info,adk_gemini=info",
                        )
                    }),
                )
                .with_target(true)
                .with_writer(std::io::stderr)
                .init();

            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("failed to create tokio runtime");

            let exit_code = rt.block_on(run_bench(
                model,
                runs,
                concurrency,
                workload,
                format,
                output,
                save_baseline,
                check_regression,
                tolerance,
                warmup,
                sweep,
                external_config,
                external_timeout,
                dry_run,
                max_cost_usd,
                confirm_cost,
                experimental,
            ));
            std::process::exit(exit_code);
        }
    }
}

// ── Build command ────────────────────────────────────────────────

fn handle_build(manifest_path: Option<PathBuf>, debug: bool) -> Result<(), String> {
    let mut cmd = std::process::Command::new("cargo");
    cmd.arg("build");

    if !debug {
        cmd.arg("--release");
    }

    if let Some(ref path) = manifest_path {
        cmd.arg("--manifest-path").arg(path);
    }

    let status = cmd.status().map_err(|e| format!("failed to run cargo build: {e}"))?;

    if status.success() {
        // Determine the target directory for reporting
        let profile_dir = if debug { "debug" } else { "release" };
        let target_dir = if let Some(ref path) = manifest_path {
            // If manifest_path is specified, target dir is relative to its parent
            let parent = Path::new(path).parent().unwrap_or(Path::new("."));
            parent.join("target").join(profile_dir)
        } else {
            PathBuf::from("target").join(profile_dir)
        };

        println!("✅ Build successful");
        println!("   profile: {profile_dir}");
        println!("   target:  {}", target_dir.display());

        // Try to find and report binary sizes
        if target_dir.exists()
            && let Ok(entries) = fs::read_dir(&target_dir)
        {
            let mut found_binary = false;
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    // On Unix, check if executable; on all platforms, skip common non-binary extensions
                    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
                    if ext == "d"
                        || ext == "rlib"
                        || ext == "rmeta"
                        || ext == "so"
                        || ext == "dylib"
                    {
                        continue;
                    }
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        if let Ok(meta) = path.metadata() {
                            let mode = meta.permissions().mode();
                            if mode & 0o111 != 0 && ext.is_empty() {
                                let size = meta.len();
                                println!(
                                    "   binary:  {} ({:.1} MB)",
                                    path.display(),
                                    size as f64 / 1_048_576.0
                                );
                                found_binary = true;
                            }
                        }
                    }
                    #[cfg(not(unix))]
                    {
                        if ext == "exe"
                            && let Ok(meta) = path.metadata()
                        {
                            let size = meta.len();
                            println!(
                                "   binary:  {} ({:.1} MB)",
                                path.display(),
                                size as f64 / 1_048_576.0
                            );
                            found_binary = true;
                        }
                    }
                }
            }
            if !found_binary {
                println!("   (no binaries found in {})", target_dir.display());
            }
        }

        Ok(())
    } else {
        std::process::exit(status.code().unwrap_or(1));
    }
}

// ── Addons command ──────────────────────────────────────────────

#[derive(Serialize)]
struct AddonInfo {
    name: &'static str,
    description: &'static str,
    priority: u8,
    features: Vec<&'static str>,
}

/// Every capability addon, as the registry `cargo adk new` composes from defines it.
fn get_builtin_addons() -> Vec<AddonInfo> {
    TemplateRegistry::builtin()
        .capability_addons
        .into_iter()
        .map(|addon| AddonInfo {
            name: addon.name,
            description: addon.description,
            priority: addon.init_priority,
            features: addon.required_features,
        })
        .collect()
}

fn print_addons(json: bool) {
    let addons = get_builtin_addons();
    if json {
        println!("{}", serde_json::to_string_pretty(&addons).unwrap_or_default());
    } else {
        println!("Available capability addons:\n");
        for addon in &addons {
            println!("  {:<12} {}", addon.name, addon.description);
        }
        println!(
            "\nUsage: cargo adk new my-agent --template llm --addon <addon> [--addon <addon> ...]"
        );
    }
}

// ── Validate command ────────────────────────────────────────────

fn run_validate(yaml: Option<&Path>, rust: Option<&Path>) -> Result<(), String> {
    if yaml.is_none() && rust.is_none() {
        return Err("provide at least one of --yaml or --rust to validate".to_string());
    }

    let mut warnings = Vec::new();
    let mut errors = Vec::new();

    if let Some(yaml_path) = yaml {
        validate_yaml(yaml_path, &mut warnings, &mut errors)?;
    }

    if let Some(rust_path) = rust {
        validate_rust(rust_path, &mut warnings, &mut errors)?;
    }

    let valid = errors.is_empty();
    let output = ValidateOutput { valid, warnings: warnings.clone(), errors: errors.clone() };
    println!("{}", serde_json::to_string_pretty(&output).unwrap_or_default());

    if valid { Ok(()) } else { Err("validation failed".to_string()) }
}

fn validate_yaml(
    path: &Path,
    warnings: &mut Vec<String>,
    errors: &mut Vec<String>,
) -> Result<(), String> {
    if !path.exists() {
        errors.push(format!("file not found: {}", path.display()));
        return Ok(());
    }

    let content =
        fs::read_to_string(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;

    // Parse as YAML and validate structure
    let value: Result<serde_json::Value, _> = serde_saphyr::from_str(&content);
    match value {
        Err(e) => {
            errors.push(format!("YAML parse error: {e}"));
            return Ok(());
        }
        Ok(doc) => {
            // Check required fields
            if doc.get("name").and_then(|v| v.as_str()).is_none_or(|s| s.is_empty()) {
                errors.push("missing required field: name".to_string());
            }
            if doc.get("model").is_none() {
                errors.push("missing required field: model".to_string());
            } else {
                let model = &doc["model"];
                if model.get("provider").and_then(|v| v.as_str()).is_none_or(|s| s.is_empty()) {
                    errors.push("missing required field: model.provider".to_string());
                }
                if model.get("model_id").and_then(|v| v.as_str()).is_none_or(|s| s.is_empty()) {
                    errors.push("missing required field: model.model_id".to_string());
                }
                // Validate provider is known
                if let Some(provider) = model.get("provider").and_then(|v| v.as_str()) {
                    let known = adk_model::catalog::KNOWN_PROVIDERS;
                    if !known.contains(&provider) {
                        warnings.push(format!(
                            "unknown model provider: '{provider}'. Known providers: {}",
                            known.join(", ")
                        ));
                    }
                    if let Some(model_id) = model.get("model_id").and_then(|v| v.as_str())
                        && let Err(error) =
                            adk_model::catalog::validate_model_selection(provider, model_id)
                    {
                        errors.push(error.to_string());
                    }
                }
            }

            // Check tools have descriptions
            if let Some(tools) = doc.get("tools").and_then(|v| v.as_array()) {
                for (i, tool) in tools.iter().enumerate() {
                    if let Some(name) = tool.get("name").and_then(|v| v.as_str())
                        && tool.get("description").is_none()
                    {
                        warnings.push(format!("tool '{name}' (index {i}) has no description"));
                    }
                }
            }
        }
    }

    Ok(())
}

fn validate_rust(
    path: &Path,
    _warnings: &mut Vec<String>,
    errors: &mut Vec<String>,
) -> Result<(), String> {
    if !path.exists() {
        errors.push(format!("file not found: {}", path.display()));
        return Ok(());
    }

    // Run cargo check on the file's parent directory if it has a Cargo.toml
    let parent = path.parent().unwrap_or(Path::new("."));
    let cargo_toml = parent.join("Cargo.toml");

    if cargo_toml.exists() {
        let output = std::process::Command::new("cargo")
            .args(["check", "--message-format=json"])
            .current_dir(parent)
            .output()
            .map_err(|e| format!("failed to run cargo check: {e}"))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            for line in stderr.lines().take(10) {
                if line.contains("error") {
                    errors.push(line.to_string());
                }
            }
            if errors.is_empty() {
                errors.push("cargo check failed (see stderr for details)".to_string());
            }
        }
    } else {
        // Just check if the file is valid Rust syntax by reading it
        let content = fs::read_to_string(path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        if let Err(e) = syn::parse_file(&content) {
            errors.push(format!("Rust syntax error: {e}"));
        }
    }

    Ok(())
}

// ── Deploy command ──────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
async fn run_deploy(
    manifest_path: PathBuf,
    environment: String,
    token: Option<String>,
    server: String,
    skip_build: bool,
    dry_run: bool,
    workspace_id_override: Option<String>,
    agent_id: Option<String>,
    stream_output: bool,
) -> Result<(), String> {
    use adk_deploy::{
        DeployClient, DeployClientConfig, DeploymentManifest, LoginRequest, PushDeploymentRequest,
        SecretSetRequest,
    };
    use sha2::{Digest, Sha256};

    let manifest_path = manifest_path.as_path();
    let manifest = DeploymentManifest::from_path(manifest_path)
        .map_err(|e| format!("failed to load manifest: {e}"))?;

    let binary_name = manifest.agent.binary.clone();

    if stream_output {
        DeployEvent::new("deploy_init")
            .with_message(&format!("deploying {} v{}", manifest.agent.name, manifest.agent.version))
            .emit();
    } else {
        println!("Deploying agent: {}", manifest.agent.name);
        println!("  version:     {}", manifest.agent.version);
        println!("  environment: {environment}");
        println!("  server:      {server}");
        if let Some(ref aid) = agent_id {
            println!("  agent_id:    {aid}");
        }
        println!();
    }

    // ── Authenticate ────────────────────────────────────────────
    if !stream_output {
        println!("Authenticating...");
    }
    let mut config = DeployClientConfig {
        endpoint: server.clone(),
        token: token.clone(),
        workspace_id: workspace_id_override.clone(),
    };

    // Try loading cached config for workspace_id and token fallback
    if let Ok(cached) = DeployClientConfig::load() {
        if config.token.is_none() && cached.token.is_some() && cached.endpoint == server {
            config.token = cached.token;
            if !stream_output {
                println!("  Using cached credentials");
            }
        }
        if config.workspace_id.is_none() {
            config.workspace_id = cached.workspace_id;
        }
    }

    let mut client = DeployClient::new(config.clone());

    // If we have a token, use it directly. Otherwise, login.
    if let Some(ref token_value) = config.token {
        client = client.with_token(token_value.clone());
        if !stream_output {
            println!("  Using provided token");
        }
    } else {
        if !stream_output {
            println!("  No token provided. Attempting login...");
        }
        let email = std::env::var("ADK_DEPLOY_EMAIL").unwrap_or_else(|_| "cli@local".to_string());
        let login_response = client
            .login_ephemeral(&LoginRequest { email, workspace_name: None })
            .await
            .map_err(|e| format!("login failed: {e}. Provide --token or set ADK_DEPLOY_TOKEN"))?;
        config.workspace_id = Some(login_response.workspace_id.clone());
        if !stream_output {
            println!("  Logged in to workspace: {}", login_response.workspace_id);
        }
    }
    if !stream_output {
        println!();
    }

    // ── Build ───────────────────────────────────────────────────
    if !skip_build {
        if stream_output {
            DeployEvent::new("build_start").emit();
        } else {
            println!("Building release binary...");
        }

        let start = std::time::Instant::now();
        let status = std::process::Command::new("cargo")
            .args(["build", "--release"])
            .status()
            .map_err(|e| format!("failed to run cargo build: {e}"))?;

        if !status.success() {
            return Err("cargo build --release failed".to_string());
        }

        let duration_ms = start.elapsed().as_millis() as u64;
        if stream_output {
            let mut ev = DeployEvent::new("build_complete");
            ev.duration_ms = Some(duration_ms);
            ev.emit();
        } else {
            println!("  Build complete ({duration_ms}ms).");
            println!();
        }
    }

    // Locate the compiled binary
    let binary_path = Path::new("target/release").join(&binary_name);
    if !binary_path.exists() {
        return Err(format!(
            "binary not found at '{}'. Run without --skip-build or check agent.binary in manifest.",
            binary_path.display()
        ));
    }

    // ── Upload secrets from .env ────────────────────────────────
    let declared_secrets: Vec<&str> = manifest.secrets.iter().map(|s| s.key.as_str()).collect();
    // Only the count is ever surfaced to the console — never a key name or value.
    let declared_count = declared_secrets.len();
    if !declared_secrets.is_empty() {
        let env_path = Path::new(".env");
        if env_path.exists() {
            if !stream_output {
                println!("Uploading secrets...");
            }
            let env_content =
                fs::read_to_string(env_path).map_err(|e| format!("failed to read .env: {e}"))?;

            let mut uploaded = 0;
            for line in env_content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((key, value)) = line.split_once('=') {
                    let key = key.trim();
                    let value = value.trim().trim_matches('"').trim_matches('\'');
                    let secret_key = key.to_lowercase().replace('_', "-");
                    if declared_secrets.contains(&secret_key.as_str()) {
                        if dry_run {
                            if !stream_output {
                                println!("  [dry-run] would upload secret ({} chars)", value.len());
                            }
                        } else {
                            client
                                .set_secret(&SecretSetRequest {
                                    environment: environment.clone(),
                                    key: secret_key.clone(),
                                    value: value.to_string(),
                                })
                                .await
                                .map_err(|e| format!("failed to set secret: {e}"))?;
                            if !stream_output {
                                println!("  ✓ uploaded secret");
                            }
                        }
                        uploaded += 1;
                    }
                }
            }
            if uploaded == 0 && !stream_output {
                println!("  No matching entries in .env for {declared_count} declared key(s).");
            }
            if !stream_output {
                println!();
            }
        } else if !stream_output {
            println!("Note: manifest declares {declared_count} key(s) but no .env file found.");
            println!("      Set secrets manually or create a .env file.");
            println!();
        }
    }

    // ── Create bundle ───────────────────────────────────────────
    if !stream_output {
        println!("Creating deployment bundle...");
    }
    let dist_dir = Path::new(".adk-deploy/dist");
    fs::create_dir_all(dist_dir).map_err(|e| format!("failed to create dist dir: {e}"))?;

    let bundle_filename = format!("{}-{}.tar.gz", manifest.agent.name, manifest.agent.version);
    let bundle_path = dist_dir.join(&bundle_filename);

    create_bundle(&bundle_path, manifest_path, &binary_path, &binary_name)?;

    // Compute SHA-256 checksum
    let bundle_bytes = fs::read(&bundle_path).map_err(|e| format!("failed to read bundle: {e}"))?;
    let bundle_size = bundle_bytes.len();
    let mut hasher = Sha256::new();
    hasher.update(&bundle_bytes);
    let checksum = hex::encode(hasher.finalize());

    if !stream_output {
        println!("  bundle:   {}", bundle_path.display());
        println!("  size:     {:.1} MB", bundle_size as f64 / 1_048_576.0);
        println!("  checksum: {checksum}");
        println!();
    }

    // ── Push deployment ─────────────────────────────────────────
    if dry_run {
        if stream_output {
            DeployEvent::new("dry_run_complete").with_message("no changes made").emit();
        } else {
            println!("Dry run complete. Would push:");
            println!("  bundle:       {}", bundle_path.display());
            println!("  size:         {:.1} MB", bundle_size as f64 / 1_048_576.0);
            println!("  environment:  {environment}");
            println!("  workspace_id: {:?}", config.workspace_id);
            if let Some(ref aid) = agent_id {
                println!("  agent_id:     {aid}");
            }
            println!("\nNo changes were made to the server.");
        }
        return Ok(());
    }

    if stream_output {
        let mut ev = DeployEvent::new("deploy_start");
        ev.environment = Some(environment.clone());
        ev.emit();
    } else {
        println!("Pushing bundle ({:.1} MB)...", bundle_size as f64 / 1_048_576.0);
    }

    let request = PushDeploymentRequest {
        workspace_id: config.workspace_id.clone(),
        environment,
        manifest,
        bundle_path: bundle_path.to_string_lossy().to_string(),
        checksum_sha256: checksum,
        binary_path: Some(format!("bin/{binary_name}")),
    };

    let response = client
        .push_deployment(&request)
        .await
        .map_err(|e| format!("deployment push failed: {e}"))?;

    if stream_output {
        let mut ev = DeployEvent::new("deploy_complete");
        ev.deployment_id = Some(response.deployment.id.clone());
        ev.status = Some(format!("{:?}", response.deployment.status));
        ev.emit();
    } else {
        println!();
        println!("Deployment successful!");
        println!("  id:       {}", response.deployment.id);
        println!("  version:  {}", response.deployment.version);
        println!("  status:   {:?}", response.deployment.status);
        println!("  endpoint: {}", response.deployment.endpoint_url);
    }

    Ok(())
}

// ── Deploy targets ──────────────────────────────────────────────

/// `cargo adk deploy --target`: the ADK platform, or a provider-neutral deploy target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum TargetName {
    /// The ADK platform control plane (`--server`)
    Platform,
    /// Dockerfile, Docker Compose and Kubernetes manifests; no cloud account needed
    Container,
    /// Agent Engine on Google Cloud (cargo-adk feature `gcp`)
    AgentEngine,
    /// Amazon ECS Express Mode (cargo-adk feature `aws`)
    EcsExpress,
    /// Azure Container Apps (cargo-adk feature `azure`)
    AzureContainerApps,
}

impl TargetName {
    fn as_str(self) -> &'static str {
        match self {
            Self::Platform => "platform",
            Self::Container => "container",
            Self::AgentEngine => "agent-engine",
            Self::EcsExpress => "ecs-express",
            Self::AzureContainerApps => "azure-container-apps",
        }
    }
}

/// How long `cargo adk deploy --target` waits for a new endpoint to pass its health check; a
/// cloud load balancer takes minutes to register its first target.
const VERIFY_TIMEOUT_SECS: u64 = 300;

/// What `cargo adk deploy --target` does.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TargetAction {
    Plan,
    Deploy { verify: bool },
    Status(String),
    Destroy(String),
}

async fn build_target(
    name: TargetName,
    project_dir: &Path,
    manifest: &adk_deploy::DeploymentManifest,
) -> Result<Box<dyn adk_deploy::targets::DeployTarget>, String> {
    match name {
        TargetName::Platform => Err("the platform is not a deploy target".to_string()),
        TargetName::Container => {
            adk_deploy::targets::container::ContainerTarget::from_manifest(project_dir, manifest)
                .map(|target| Box::new(target) as Box<dyn adk_deploy::targets::DeployTarget>)
                .map_err(|e| e.to_string())
        }
        #[cfg(feature = "gcp")]
        TargetName::AgentEngine => adk_deploy::gcp::AgentEngineTarget::from_manifest(manifest)
            .map(|target| Box::new(target) as Box<dyn adk_deploy::targets::DeployTarget>)
            .map_err(|e| e.to_string()),
        #[cfg(not(feature = "gcp"))]
        TargetName::AgentEngine => Err(missing_target_feature(name, "gcp")),
        #[cfg(feature = "aws")]
        TargetName::EcsExpress => adk_deploy::aws::EcsExpressTarget::from_manifest(manifest)
            .await
            .map(|target| Box::new(target) as Box<dyn adk_deploy::targets::DeployTarget>)
            .map_err(|e| e.to_string()),
        #[cfg(not(feature = "aws"))]
        TargetName::EcsExpress => Err(missing_target_feature(name, "aws")),
        #[cfg(feature = "azure")]
        TargetName::AzureContainerApps => {
            adk_deploy::azure::ContainerAppsTarget::from_manifest(manifest)
                .map(|target| Box::new(target) as Box<dyn adk_deploy::targets::DeployTarget>)
                .map_err(|e| e.to_string())
        }
        #[cfg(not(feature = "azure"))]
        TargetName::AzureContainerApps => Err(missing_target_feature(name, "azure")),
    }
}

#[cfg(any(not(feature = "gcp"), not(feature = "aws"), not(feature = "azure")))]
fn missing_target_feature(name: TargetName, feature: &str) -> String {
    format!(
        "--target {} needs cargo-adk built with the `{feature}` feature: cargo install cargo-adk --features {feature}",
        name.as_str()
    )
}

/// The image `--target` deploys: `--image`, then `[targets.<name>] image`, then the container
/// target's `<agent name>:<version>`.
fn resolve_image(
    name: TargetName,
    image: Option<String>,
    project_dir: &Path,
    manifest: &adk_deploy::DeploymentManifest,
) -> Result<String, String> {
    if let Some(image) = image {
        return Ok(image);
    }
    let configured = manifest
        .targets
        .get(name.as_str())
        .and_then(|table| table.get("image"))
        .and_then(serde_json::Value::as_str);
    if let Some(image) = configured {
        return Ok(image.to_string());
    }
    if name == TargetName::Container {
        let target =
            adk_deploy::targets::container::ContainerTarget::from_manifest(project_dir, manifest)
                .map_err(|e| e.to_string())?;
        return Ok(target.default_image(manifest));
    }
    Err(format!(
        "--target {} needs a container image: pass --image or set image in [targets.{}]",
        name.as_str(),
        name.as_str()
    ))
}

async fn run_target(
    name: TargetName,
    manifest_path: &Path,
    image: Option<String>,
    action: TargetAction,
) -> Result<(), String> {
    use adk_deploy::DeploymentManifest;
    use adk_deploy::targets::{DeployRequest, verify_endpoint_within};

    let manifest = DeploymentManifest::from_path(manifest_path)
        .map_err(|e| format!("failed to load manifest: {e}"))?;
    let project_dir = match manifest_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let target = build_target(name, &project_dir, &manifest).await?;

    match action {
        TargetAction::Status(id) => {
            let status = target.status(&id).await.map_err(|e| e.to_string())?;
            println!("{}", serde_json::to_string_pretty(&status).unwrap_or_default());
            return Ok(());
        }
        TargetAction::Destroy(id) => {
            target.destroy(&id).await.map_err(|e| e.to_string())?;
            println!("Removed {id} from target {}", name.as_str());
            return Ok(());
        }
        TargetAction::Plan | TargetAction::Deploy { .. } => {}
    }

    let image = resolve_image(name, image, &project_dir, &manifest)?;
    let request = DeployRequest::new(manifest, image);
    let plan = target.plan(&request).map_err(|e| e.to_string())?;
    print_plan(&plan);

    match action {
        TargetAction::Plan => {
            let written = write_plan(name, &project_dir, &request.manifest, &plan).await?;
            println!("\nWrote {} file(s) to {}", plan.resources.len(), written.display());
            Ok(())
        }
        TargetAction::Deploy { verify } => {
            println!("\nDeploying to target {}...", name.as_str());
            let outcome = target.deploy(&request).await.map_err(|e| e.to_string())?;
            println!("{}", serde_json::to_string_pretty(&outcome).unwrap_or_default());
            if let (true, Some(endpoint)) = (verify, outcome.endpoint.as_deref()) {
                println!(
                    "Checking {endpoint} (up to {VERIFY_TIMEOUT_SECS}s for it to pass its health check)..."
                );
                let report = verify_endpoint_within(
                    endpoint,
                    &plan.runtime,
                    std::time::Duration::from_secs(VERIFY_TIMEOUT_SECS),
                    std::time::Duration::from_secs(10),
                )
                .await
                .map_err(|e| e.to_string())?;
                println!(
                    "Verified {endpoint}: health {}, unauthenticated API {}",
                    report.health_status, report.unauthenticated_status
                );
                for warning in &report.warnings {
                    println!("  warning: {warning}");
                }
            }
            Ok(())
        }
        TargetAction::Status(_) | TargetAction::Destroy(_) => Ok(()),
    }
}

fn print_plan(plan: &adk_deploy::targets::DeployPlan) {
    let runtime = &plan.runtime;
    println!(
        "Plan for target {}: {} {} from image {}",
        plan.target, runtime.name, runtime.version, runtime.image
    );
    for resource in &plan.resources {
        println!("  {:<40} {}", resource.kind, resource.name);
    }
    let secrets: Vec<&str> = runtime.secret_keys().into_iter().collect();
    if secrets.is_empty() {
        println!("Secrets: none");
    } else {
        println!("Secrets from the provider's secret store: {}", secrets.join(", "));
    }
    println!(
        "Ingress: {}; callers authenticate: {}",
        if runtime.public { "public" } else { "internal" },
        if runtime.auth_required { "yes" } else { "no" }
    );
    for warning in &runtime.warnings {
        println!("  warning: {warning}");
    }
}

/// Writes the plan's resources: the container target's files into its output directory, and
/// every other target's provider requests into `.adk-deploy/<target>/`.
async fn write_plan(
    name: TargetName,
    project_dir: &Path,
    manifest: &adk_deploy::DeploymentManifest,
    plan: &adk_deploy::targets::DeployPlan,
) -> Result<PathBuf, String> {
    if name == TargetName::Container {
        let target =
            adk_deploy::targets::container::ContainerTarget::from_manifest(project_dir, manifest)
                .map_err(|e| e.to_string())?;
        return target.write_files(plan).await.map_err(|e| e.to_string());
    }
    let dir = project_dir.join(".adk-deploy").join(name.as_str());
    fs::create_dir_all(&dir).map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
    for resource in &plan.resources {
        let file: String = resource
            .kind
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
            .collect();
        let path = dir.join(format!("{file}.json"));
        fs::write(&path, &resource.body)
            .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    }
    Ok(dir)
}

// ── Bench command ───────────────────────────────────────────────

/// The workload file an external harness reads: the workload this run measured, calling the
/// `model` it measured in place of the one the workload names. `requested` is `--workload`,
/// a file or the name of a built-in workload.
#[cfg(feature = "bench")]
fn external_workload(name: &str, model: &str, requested: Option<&str>) -> Result<String, String> {
    let file = requested.map(std::path::Path::new).filter(|path| path.exists());
    let mut workload = match file {
        Some(path) => adk_bench::load_workload(path).map_err(|e| e.to_string())?,
        None => adk_bench::builtin_workloads()
            .into_iter()
            .chain([adk_bench::multi_agent_delegation_workload()])
            .find(|w| w.name == name)
            .ok_or_else(|| format!("no built-in workload is named '{name}'"))?,
    };
    workload.model = model.to_string();
    serde_json::to_string_pretty(&workload).map_err(|e| e.to_string())
}

#[cfg(feature = "bench")]
#[allow(clippy::too_many_arguments)]
async fn run_bench(
    model: String,
    runs: usize,
    concurrency: usize,
    workload: Option<String>,
    format: String,
    output: Option<PathBuf>,
    save_baseline: bool,
    check_regression: bool,
    tolerance: f64,
    warmup: usize,
    sweep: bool,
    external_config: Option<PathBuf>,
    external_timeout: u64,
    dry_run: bool,
    max_cost_usd: Option<f64>,
    confirm_cost: bool,
    experimental: bool,
) -> i32 {
    use adk_bench::{
        BenchConfig, BenchRunner, ComparisonResult, ExternalRunner, OutputFormat,
        format_comparison, format_result, load_external_configs,
    };

    // Parse output format
    let output_format = match format.as_str() {
        "json" => OutputFormat::Json,
        "markdown" => OutputFormat::Markdown,
        _ => OutputFormat::Table,
    };

    // Load external framework configs if provided
    let external_frameworks = if let Some(ref config_path) = external_config {
        match load_external_configs(config_path) {
            Ok(configs) => configs,
            Err(e) => {
                eprintln!("Error loading external config: {e}");
                return 1;
            }
        }
    } else {
        Vec::new()
    };

    // Build concurrency sweep levels
    let concurrency_sweep = if sweep { Some(vec![1, 2, 4, 8, 16, 32, 64]) } else { None };

    // Construct BenchConfig from CLI flags
    let requested_workload = workload.clone();
    let config = BenchConfig {
        model,
        runs,
        concurrency,
        workload,
        output_format,
        output_path: output.clone(),
        warmup,
        save_baseline,
        check_regression,
        tolerance,
        external_frameworks,
        external_timeout_secs: external_timeout,
        concurrency_sweep,
        dry_run,
        max_cost_usd,
        confirm_cost,
        experimental,
        ..Default::default()
    };

    // Construct and run BenchRunner
    let runner = BenchRunner::new(config);
    let results = match runner.run().await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Error: {e}");
            return 1;
        }
    };

    // If dry-run, results are empty and we're done
    if dry_run {
        return 0;
    }

    // Run external frameworks if configured
    let external_results = if let Some(ref config_path) = external_config {
        let ext_runner = ExternalRunner::new(external_timeout);
        let configs = match load_external_configs(config_path) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("Warning: failed to reload external configs: {e}");
                Vec::new()
            }
        };

        // Serialize the first workload to a temp file for external runners
        let workload_file = results.first().and_then(|first_result| {
            let tmp_path = std::env::temp_dir()
                .join(format!("adk-bench-workload-{}.json", std::process::id()));
            let written = external_workload(
                &first_result.workload_name,
                &first_result.model,
                requested_workload.as_deref(),
            )
            .and_then(|json| std::fs::write(&tmp_path, json).map_err(|e| e.to_string()));
            match written {
                Ok(()) => Some(tmp_path),
                Err(e) => {
                    eprintln!("Warning: skipping external frameworks, no workload to send: {e}");
                    None
                }
            }
        });

        let mut ext_results = Vec::new();
        if let Some(tmp) = workload_file {
            let workload_path = tmp.to_string_lossy();
            for ext_config in &configs {
                match ext_runner.run(ext_config, &workload_path).await {
                    Ok(metrics) => ext_results.push(metrics),
                    Err(e) => {
                        eprintln!("Warning: external framework '{}' failed: {e}", ext_config.name);
                    }
                }
            }
            let _ = std::fs::remove_file(&tmp);
        }

        ext_results
    } else {
        Vec::new()
    };

    // Format and output results
    let formatted = if external_results.is_empty() {
        // Format individual results
        results.iter().map(|r| format_result(r, output_format)).collect::<Vec<_>>().join("\n\n")
    } else if let Some(first_result) = results.first() {
        // Format comparison with external frameworks
        let comparison = ComparisonResult { adk_result: first_result.clone(), external_results };
        format_comparison(&comparison, output_format)
    } else {
        String::new()
    };

    // Write output
    if let Some(ref output_path) = output {
        if let Err(e) = std::fs::write(output_path, &formatted) {
            eprintln!("Error writing output to {}: {e}", output_path.display());
            return 1;
        }
    } else {
        println!("{formatted}");
    }

    // Save baseline if requested
    if save_baseline && let Err(e) = runner.save_baseline(&results) {
        eprintln!("Error saving baseline: {e}");
        return 1;
    }

    // Check regression if requested
    if check_regression {
        match runner.check_regression(&results) {
            Ok(regressions) => {
                if !regressions.is_empty() {
                    eprintln!("Regressions detected:");
                    for reg in &regressions {
                        eprintln!(
                            "  {} [{}]: baseline={:.1} current={:.1} degradation={:.1}%",
                            reg.metric_name,
                            reg.workload_name,
                            reg.baseline_value,
                            reg.current_value,
                            reg.degradation * 100.0,
                        );
                    }
                    return 2;
                }
            }
            Err(e) => {
                eprintln!("Error checking regression: {e}");
                return 1;
            }
        }
    }

    0
}

/// Create a .tar.gz bundle with paths that have NO `./` prefix.
fn create_bundle(
    bundle_path: &Path,
    manifest_path: &Path,
    binary_path: &Path,
    binary_name: &str,
) -> Result<(), String> {
    use flate2::Compression;
    use flate2::write::GzEncoder;

    let file =
        fs::File::create(bundle_path).map_err(|e| format!("failed to create bundle file: {e}"))?;
    let encoder = GzEncoder::new(file, Compression::default());
    let mut archive = tar::Builder::new(encoder);

    let manifest_bytes =
        fs::read(manifest_path).map_err(|e| format!("failed to read manifest: {e}"))?;
    let mut header = tar::Header::new_gnu();
    header.set_size(manifest_bytes.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    archive
        .append_data(&mut header, "adk-deploy.toml", manifest_bytes.as_slice())
        .map_err(|e| format!("failed to add manifest to bundle: {e}"))?;

    let binary_bytes = fs::read(binary_path).map_err(|e| format!("failed to read binary: {e}"))?;
    let mut header = tar::Header::new_gnu();
    header.set_size(binary_bytes.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    let bin_path = format!("bin/{binary_name}");
    archive
        .append_data(&mut header, &bin_path, binary_bytes.as_slice())
        .map_err(|e| format!("failed to add binary to bundle: {e}"))?;

    archive.finish().map_err(|e| format!("failed to finalize bundle: {e}"))?;

    Ok(())
}

// ── Templates command ───────────────────────────────────────────

fn get_builtin_templates() -> Vec<TemplateInfo> {
    vec![
        TemplateInfo {
            name: "basic",
            description: "Basic LLM agent with interactive console",
            default_provider: "gemini",
            features: vec!["minimal"],
        },
        TemplateInfo {
            name: "tools",
            description: "Agent with custom function tools using #[tool] macro",
            default_provider: "gemini",
            features: vec!["minimal", "tools"],
        },
        TemplateInfo {
            name: "rag",
            description: "RAG agent with document ingestion and vector search",
            default_provider: "gemini",
            features: vec!["minimal", "rag"],
        },
        TemplateInfo {
            name: "api",
            description: "REST API server exposing the agent over HTTP",
            default_provider: "gemini",
            features: vec!["minimal", "server"],
        },
        TemplateInfo {
            name: "openai",
            description: "OpenAI-powered agent (gpt-6.2-sol)",
            default_provider: "openai",
            features: vec!["agents", "models", "openai", "runner", "sessions"],
        },
        TemplateInfo {
            name: "a2a",
            description: "A2A protocol agent with agent card and JSON-RPC endpoint",
            default_provider: "gemini",
            features: vec!["standard"],
        },
        TemplateInfo {
            name: "managed-agents",
            description: "Anthropic Managed Agents session with SSE streaming",
            default_provider: "anthropic",
            features: vec!["agents", "models", "anthropic"],
        },
    ]
}

fn print_templates(template_dir: Option<&Path>) {
    let mut registry = TemplateRegistry::builtin();
    if let Some(dir) = template_dir
        && let Err(e) = registry.load_custom_dir(dir)
    {
        eprintln!("warning: {e}");
    }

    println!("Available templates:\n");

    println!("  Agent Types:");
    for t in &registry.agent_templates {
        println!("    {:<14} {}", t.name, t.description);
    }

    println!("\n  Enterprise Patterns:");
    for p in &registry.enterprise_patterns {
        println!("    {:<14} {}", p.name, p.description);
    }

    println!("\n  Aliases:");
    println!("    {:<14} Alias for llm", "basic");
    println!("    {:<14} Alias for a2a-server", "a2a");

    println!("\n  Other:");
    println!("    {:<14} Anthropic Managed Agents session with SSE streaming", "managed-agents");

    println!("\n  Addons (composable with any compatible template):");
    for addon in &registry.capability_addons {
        println!("    --addon {:<12} {}", addon.name, addon.description);
    }

    println!("\nUsage:");
    println!("  cargo adk new my-agent --template llm");
    println!("  cargo adk new my-agent --template llm --addon server --addon sessions");
    println!("  cargo adk new my-agent --template production");
    println!("  cargo adk new my-agent --template graph --provider openai");
}

fn print_templates_json(template_dir: Option<&Path>) {
    let mut templates = get_builtin_templates();

    // Include composable registry templates and patterns not already listed.
    let registry = TemplateRegistry::builtin();
    for t in &registry.agent_templates {
        if !templates.iter().any(|info| info.name == t.name) {
            templates.push(TemplateInfo {
                name: t.name,
                description: t.description,
                default_provider: t.default_provider,
                features: t.required_features.clone(),
            });
        }
    }
    for p in &registry.enterprise_patterns {
        if !templates.iter().any(|info| info.name == p.name) {
            let default_provider = registry
                .resolve_template(p.base_template)
                .map(|t| t.default_provider)
                .unwrap_or("gemini");
            templates.push(TemplateInfo {
                name: p.name,
                description: p.description,
                default_provider,
                features: vec![],
            });
        }
    }

    // Load custom templates from directory if provided
    if let Some(dir) = template_dir
        && let Ok(entries) = fs::read_dir(dir)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "toml")
                && let Ok(content) = fs::read_to_string(&path)
            {
                // Parse custom template manifest (name, description)
                if let Ok(value) = content.parse::<toml::Value>() {
                    let name = value.get("name").and_then(|v| v.as_str()).unwrap_or("custom");
                    let desc = value.get("description").and_then(|v| v.as_str()).unwrap_or("");
                    let provider =
                        value.get("provider").and_then(|v| v.as_str()).unwrap_or("gemini");
                    // We leak the strings here since TemplateInfo uses &'static str
                    // For JSON output this is fine — process exits after printing
                    templates.push(TemplateInfo {
                        name: Box::leak(name.to_string().into_boxed_str()),
                        description: Box::leak(desc.to_string().into_boxed_str()),
                        default_provider: Box::leak(provider.to_string().into_boxed_str()),
                        features: vec!["minimal"],
                    });
                }
            }
        }
    }

    println!("{}", serde_json::to_string_pretty(&templates).unwrap_or_default());
}

// ── Scaffolding commands ────────────────────────────────────────

/// Templates that still use the legacy generators in this binary instead of
/// the composable registry (template + addon composition).
const LEGACY_ONLY_TEMPLATES: &[&str] = &["managed-agents"];

/// Determine whether to use the composable system for a given template.
///
/// Everything routes through the composable registry except the few
/// `LEGACY_ONLY_TEMPLATES` that have no composable equivalent yet. Unknown
/// template names also go composable so the registry produces the
/// canonical "unknown template" error.
fn should_use_composable(template: &str, _addons: &[String]) -> bool {
    !LEGACY_ONLY_TEMPLATES.contains(&template)
}

/// The default provider for a template when `--provider` is not given.
///
/// Looks up the template (or pattern base template) in the registry;
/// falls back to "gemini" for legacy-only and unknown names.
fn default_provider_for(template: &str, template_dir: Option<&Path>) -> String {
    let mut registry = TemplateRegistry::builtin();
    if let Some(dir) = template_dir {
        // Errors surface later during project creation; default resolution
        // just falls back to the built-ins.
        let _ = registry.load_custom_dir(dir);
    }
    if let Some(tmpl) = registry.resolve_template(template) {
        return tmpl.default_provider.to_string();
    }
    if let Some(pattern) = registry.resolve_pattern(template)
        && let Some(base) = registry.resolve_template(pattern.base_template)
    {
        return base.default_provider.to_string();
    }
    if template == "managed-agents" {
        return "anthropic".to_string();
    }
    "gemini".to_string()
}

/// Rejects a name `cargo` would refuse in the generated `Cargo.toml`, before any file is
/// written: the same rules as `cargo new`.
fn check_project_name(name: &str) -> Result<(), String> {
    // Keywords of the 2024 edition, reserved ones included, and the built-in `test` crate.
    const RESERVED: &[&str] = &[
        "Self", "abstract", "as", "async", "await", "become", "box", "break", "const", "continue",
        "crate", "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "gen", "if",
        "impl", "in", "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv",
        "pub", "ref", "return", "self", "static", "struct", "super", "test", "trait", "true",
        "try", "type", "typeof", "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
        "_",
    ];
    // Directories cargo writes under `target/`, which the project's binary would collide with.
    const BUILD_DIRECTORIES: &[&str] = &["build", "deps", "examples", "incremental"];

    let problem = if name.is_empty() {
        "it is empty".to_string()
    } else if name.starts_with(|c: char| c.is_ascii_digit()) {
        "it starts with a digit".to_string()
    } else if let Some(c) = name.chars().find(|c| !(c.is_alphanumeric() || matches!(c, '-' | '_')))
    {
        format!("it contains {c:?}")
    } else if name.starts_with('-') {
        "it starts with '-'".to_string()
    } else if RESERVED.contains(&name) {
        "it is a reserved word in Rust".to_string()
    } else if BUILD_DIRECTORIES.contains(&name) {
        "it is one of cargo's build directory names".to_string()
    } else {
        return Ok(());
    };
    Err(format!(
        "invalid project name '{name}': {problem}. Use letters, digits, '-' and '_', starting with \
         a letter, such as `my-agent`; --output-dir sets the directory the project goes in"
    ))
}

#[allow(clippy::too_many_arguments)]
fn create_project(
    name: &str,
    template: &str,
    provider: &str,
    model_override: Option<&str>,
    output_dir: Option<&Path>,
    json_output: bool,
    with_yaml: bool,
    addons: &[String],
    template_dir: Option<&Path>,
    dry_run: bool,
) -> Result<(), String> {
    check_project_name(name)?;
    get_provider_config(provider)?;

    if should_use_composable(template, addons) {
        return create_project_composable(
            name,
            template,
            provider,
            model_override,
            output_dir,
            json_output,
            with_yaml,
            addons,
            template_dir,
            dry_run,
        );
    }

    // Legacy path: use existing generate_* functions for backward compatibility
    let base_dir = output_dir.unwrap_or_else(|| Path::new("."));
    let project_path = base_dir.join(name);

    if project_path.exists() {
        return Err(format!("directory '{}' already exists", project_path.display()));
    }

    let (cargo_toml, main_rs, env_example) = match template {
        "basic" => generate_basic(name, provider),
        "tools" => generate_tools(name, provider),
        "rag" => generate_rag(name, provider),
        "api" => generate_api(name, provider),
        "openai" => generate_basic(name, "openai"),
        "a2a" => generate_a2a(name, provider, with_yaml),
        "managed-agents" => generate_managed_agents(name, provider),
        _ => {
            return Err(format!(
                "unknown template '{template}'. Run `cargo adk templates` to see options"
            ));
        }
    };

    // Create project structure
    fs::create_dir_all(project_path.join("src")).map_err(|e| e.to_string())?;
    fs::write(project_path.join("Cargo.toml"), &cargo_toml).map_err(|e| e.to_string())?;
    fs::write(project_path.join("src/main.rs"), &main_rs).map_err(|e| e.to_string())?;
    fs::write(project_path.join(".env.example"), &env_example).map_err(|e| e.to_string())?;
    fs::write(project_path.join(".gitignore"), "/target\n.env\n").map_err(|e| e.to_string())?;

    let mut files_created = vec![
        "Cargo.toml".to_string(),
        "src/main.rs".to_string(),
        ".env.example".to_string(),
        ".gitignore".to_string(),
    ];

    // Generate YAML agent definition if requested
    if with_yaml {
        let yaml_content = generate_yaml_definition(name, provider, template, model_override);
        fs::create_dir_all(project_path.join("agents")).map_err(|e| e.to_string())?;
        let yaml_filename = format!("agents/{name}.yaml");
        fs::write(project_path.join(&yaml_filename), &yaml_content).map_err(|e| e.to_string())?;
        files_created.push(yaml_filename);
    }

    if json_output {
        let output = NewProjectOutput {
            project_dir: project_path.to_string_lossy().to_string(),
            template: template.to_string(),
            provider: provider.to_string(),
            files_created,
        };
        println!("{}", serde_json::to_string_pretty(&output).unwrap_or_default());
    } else {
        println!("Created ADK agent project: {}/", project_path.display());
        println!("  template: {template}");
        println!("  provider: {provider}");
        if with_yaml {
            println!("  yaml:     agents/{name}.yaml");
        }
        println!();
        println!("Next steps:");
        println!("  cd {}", project_path.display());
        println!("  cp .env.example .env    # add your API key");
        println!("  cargo run");
    }

    Ok(())
}

/// Create a project using the composable system (registry → composition → codegen).
///
/// This handles new templates, enterprise patterns, and legacy templates with addons.
#[allow(clippy::too_many_arguments)]
fn create_project_composable(
    name: &str,
    template: &str,
    provider: &str,
    model_override: Option<&str>,
    output_dir: Option<&Path>,
    json_output: bool,
    with_yaml: bool,
    addons: &[String],
    template_dir: Option<&Path>,
    dry_run: bool,
) -> Result<(), String> {
    let mut registry = TemplateRegistry::builtin();
    if let Some(dir) = template_dir {
        registry.load_custom_dir(dir)?;
    }

    // Determine the base template and effective addons
    let (base_template, effective_addons) =
        if let Some(pattern) = registry.resolve_pattern(template) {
            // Enterprise pattern: resolve to base_template + pattern addons + user addons
            let mut all_addons: Vec<String> =
                pattern.included_addons.iter().map(|a| a.to_string()).collect();
            for addon in addons {
                if !all_addons.contains(addon) {
                    all_addons.push(addon.clone());
                }
            }
            (pattern.base_template.to_string(), all_addons)
        } else {
            // Direct template (new composable or legacy with addons)
            (template.to_string(), addons.to_vec())
        };

    // Convert addons to &str slice for resolve_composition
    let addon_refs: Vec<&str> = effective_addons.iter().map(|s| s.as_str()).collect();

    // Resolve composition
    let mut manifest = resolve_composition(&registry, &base_template, &addon_refs, provider)
        .map_err(|e| e.to_string())?;

    if adk_model::catalog::requires_explicit_model(provider) && model_override.is_none() {
        return Err(format!(
            "provider '{provider}' uses account-, region-, or deployment-scoped model IDs; pass --model with an ID available to your endpoint"
        ));
    }

    // Apply model override if provided
    if let Some(model_id) = model_override {
        adk_model::catalog::validate_model_selection(provider, model_id)
            .map_err(|error| error.to_string())?;
        manifest.model_override = Some(model_id.to_string());
    }

    // Generate project files
    let mut files = generate_project_with_registry(&registry, &manifest, name);

    // A pattern's README names the pattern, unless its template ships its own README.
    if let Some(pattern) = registry.resolve_pattern(template) {
        let generic = generate_readme(&manifest, name);
        if let Some(readme) =
            files.iter_mut().find(|f| f.path == "README.md" && f.content == generic)
        {
            readme.content = generate_pattern_readme(&manifest, name, pattern);
        }
    }

    // Optionally include a YAML agent definition
    if with_yaml {
        files.push(cargo_adk::composition::GeneratedFile {
            path: format!("agents/{name}.yaml"),
            content: generate_yaml_definition(
                name,
                provider,
                &manifest.template_name,
                model_override,
            ),
        });
    }

    // Handle dry-run mode
    if dry_run {
        let dry_output = DryRunOutput {
            files: files
                .iter()
                .map(|f| DryRunFile { path: f.path.clone(), size_bytes: f.content.len() })
                .collect(),
            feature_set: manifest.feature_set.iter().cloned().collect(),
            dependencies: std::iter::once(format!("adk-rust = {ADK_VERSION}"))
                .chain(
                    manifest
                        .dependencies
                        .iter()
                        .map(|d| format!("{} = {}", d.crate_name, d.version)),
                )
                .collect(),
            env_vars: manifest.env_vars.iter().map(|(k, _)| k.clone()).collect(),
        };

        if json_output {
            println!("{}", serde_json::to_string_pretty(&dry_output).unwrap_or_default());
        } else {
            println!("Dry run — files that would be generated:\n");
            for file in &dry_output.files {
                println!("  {:<20} ({} bytes)", file.path, file.size_bytes);
            }
            println!("\nFeatures: [{}]", dry_output.feature_set.join(", "));
            if !dry_output.env_vars.is_empty() {
                println!("Env vars: {}", dry_output.env_vars.join(", "));
            }
            println!("\nNo files were written to disk.");
        }
        return Ok(());
    }

    // Write files to disk
    let base_dir = output_dir.unwrap_or_else(|| Path::new("."));
    let project_path = base_dir.join(name);

    if project_path.exists() {
        return Err(format!("directory '{}' already exists", project_path.display()));
    }

    for file in &files {
        let file_path = project_path.join(&file.path);
        if let Some(parent) = file_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("failed to create directory: {e}"))?;
        }
        fs::write(&file_path, &file.content)
            .map_err(|e| format!("failed to write {}: {e}", file.path))?;
    }

    // Build output
    let files_created: Vec<String> = files.iter().map(|f| f.path.clone()).collect();

    if json_output {
        let output = NewProjectOutput {
            project_dir: project_path.to_string_lossy().to_string(),
            template: template.to_string(),
            provider: provider.to_string(),
            files_created,
        };
        println!("{}", serde_json::to_string_pretty(&output).unwrap_or_default());
    } else {
        println!("Created ADK agent project: {}/", project_path.display());
        println!("  template: {template}");
        println!("  provider: {provider}");
        if !effective_addons.is_empty() {
            println!("  addons:   {}", effective_addons.join(", "));
        }
        if !manifest.warnings.is_empty() {
            println!();
            for warning in &manifest.warnings {
                println!("  ⚠ {warning}");
            }
        }
        println!();
        println!("Next steps:");
        println!("  cd {}", project_path.display());
        if base_template == "website" {
            // A website needs no key to build or serve (spec 3.5 §7.17).
            println!("  cargo run -- check         # build and run the launch gate");
            println!(
                "  cargo run                  # serve the site and its edge on 127.0.0.1:8080"
            );
        } else {
            println!("  cp .env.example .env    # add your API key");
            println!("  cargo run");
        }
    }

    Ok(())
}

// ── YAML generation ─────────────────────────────────────────────

fn generate_yaml_definition(
    name: &str,
    provider: &str,
    template: &str,
    model_override: Option<&str>,
) -> String {
    let model_id = model_override.unwrap_or(match provider {
        "openai" => adk_model::catalog::OPENAI_DEFAULT,
        "anthropic" => adk_model::catalog::ANTHROPIC_DEFAULT,
        "deepseek" => adk_model::catalog::DEEPSEEK_DEFAULT,
        "ollama" => adk_model::catalog::OLLAMA_DEFAULT,
        "groq" => adk_model::catalog::GROQ_DEFAULT,
        "openrouter" => adk_model::catalog::OPENROUTER_DEFAULT,
        "fireworks" => adk_model::catalog::FIREWORKS_DEFAULT,
        "together" => adk_model::catalog::TOGETHER_DEFAULT,
        "cerebras" => adk_model::catalog::CEREBRAS_DEFAULT,
        "sambanova" => adk_model::catalog::SAMBANOVA_DEFAULT,
        "bedrock" => "global.anthropic.claude-sonnet-5-5",
        "azure-ai" => "gpt-5.5",
        "xai" => adk_model::catalog::XAI_DEFAULT,
        "mistral" => adk_model::catalog::MISTRAL_DEFAULT,
        "perplexity" => adk_model::catalog::PERPLEXITY_DEFAULT,
        "minimax" => adk_model::catalog::MINIMAX_DEFAULT,
        "bytedance" => "doubao-1-5-pro-256k",
        "zhipu" => adk_model::catalog::ZHIPU_DEFAULT,
        "baidu" => adk_model::catalog::BAIDU_DEFAULT,
        "cohere" => adk_model::catalog::COHERE_DEFAULT,
        _ => adk_model::catalog::GEMINI_DEFAULT,
    });

    let tools_section = match template {
        "tools" => "\ntools:\n  - name: greet\n",
        "rag" => "\ntools:\n  - name: rag_search\n",
        _ => "",
    };

    format!(
        r#"# {name} — YAML agent definition
# Hot-reloadable via adk-server (yaml-agent feature)
# Mirrors the Rust agent configuration for runtime use.

name: {name}
description: "A helpful AI assistant"

model:
  provider: {provider}
  model_id: {model_id}

instructions: |
  You are a friendly assistant. Be concise and helpful.
{tools_section}"#
    )
}

// ── Template generators ─────────────────────────────────────────

fn provider_features(provider: &str) -> Vec<&'static str> {
    match provider {
        "openai" => vec!["agents", "models", "openai", "runner", "sessions"],
        "anthropic" => vec!["agents", "models", "anthropic", "runner", "sessions"],
        _ => vec!["minimal"],
    }
}

fn adk_rust_dep(features: &[&str]) -> String {
    format!(
        r#"adk-rust = {{ version = "{ADK_VERSION}", default-features = false, features = [{}] }}"#,
        features.iter().map(|feature| format!(r#""{feature}""#)).collect::<Vec<_>>().join(", ")
    )
}

fn provider_dep(provider: &str) -> (String, String, &'static str) {
    use adk_model::catalog::{ANTHROPIC_DEFAULT, GEMINI_DEFAULT, OPENAI_DEFAULT};
    match provider {
        "openai" => (
            adk_rust_dep(&provider_features(provider)),
            format!(
                r#"let model = adk_rust::model::openai::OpenAIClient::new(
        adk_rust::model::openai::OpenAIConfig::new(&api_key, "{OPENAI_DEFAULT}"),
    )?;"#
            ),
            "OPENAI_API_KEY",
        ),
        "anthropic" => (
            adk_rust_dep(&provider_features(provider)),
            format!(
                r#"let model = adk_rust::model::anthropic::AnthropicClient::new(
        adk_rust::model::anthropic::AnthropicConfig::new(&api_key, "{ANTHROPIC_DEFAULT}"),
    )?;"#
            ),
            "ANTHROPIC_API_KEY",
        ),
        _ => (
            adk_rust_dep(&provider_features("gemini")),
            format!(
                r#"let model = adk_rust::model::GeminiModel::new(&api_key, "{GEMINI_DEFAULT}")?;"#
            ),
            "GOOGLE_API_KEY",
        ),
    }
}

fn generate_basic(name: &str, provider: &str) -> (String, String, String) {
    let (dep, model_code, env_var) = provider_dep(provider);
    let cargo = format!(
        r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2024"

[dependencies]
{dep}
tokio = {{ version = "1", features = ["full"] }}
dotenvy = "0.15"
anyhow = "1"
"#
    );

    let main = format!(
        r#"use adk_rust::prelude::*;
use adk_rust::Launcher;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {{
    dotenvy::dotenv().ok();
    let api_key = std::env::var("{env_var}")?;

    {model_code}

    let agent = LlmAgentBuilder::new("{name}")
        .description("A helpful AI assistant")
        .instruction("You are a friendly assistant. Be concise and helpful.")
        .model(Arc::new(model))
        .build()?;

    Launcher::new(Arc::new(agent)).run().await?;
    Ok(())
}}
"#
    );

    let env = format!("{env_var}=your-api-key-here\n");
    (cargo, main, env)
}

fn generate_tools(name: &str, provider: &str) -> (String, String, String) {
    let (dep, model_code, env_var) = provider_dep(provider);
    let cargo = format!(
        r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2024"

[dependencies]
{dep}
adk-tool = "{ADK_VERSION}"
tokio = {{ version = "1", features = ["full"] }}
dotenvy = "0.15"
anyhow = "1"
serde = {{ version = "1", features = ["derive"] }}
serde_json = "1"
schemars = "1"
"#
    );

    let main = format!(
        r#"use adk_rust::prelude::*;
use adk_rust::Launcher;
use adk_tool::{{tool, AdkError}};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{{json, Value}};
use std::sync::Arc;

#[derive(Deserialize, JsonSchema)]
struct GreetArgs {{
    /// Name of the person to greet
    name: String,
    /// Greeting style: formal or casual
    style: Option<String>,
}}

/// Greet a person by name.
#[tool]
async fn greet(args: GreetArgs) -> std::result::Result<Value, AdkError> {{
    let greeting = match args.style.as_deref() {{
        Some("formal") => format!("Good day, {{}}. How may I assist you?", args.name),
        _ => format!("Hey {{}}! What's up?", args.name),
    }};
    Ok(json!({{ "greeting": greeting }}))
}}

#[tokio::main]
async fn main() -> anyhow::Result<()> {{
    dotenvy::dotenv().ok();
    let api_key = std::env::var("{env_var}")?;

    {model_code}

    let agent = LlmAgentBuilder::new("{name}")
        .description("Assistant with custom tools")
        .instruction("You are a helpful assistant. Use the greet tool when asked to greet someone.")
        .model(Arc::new(model))
        .tool(Arc::new(Greet))
        .build()?;

    Launcher::new(Arc::new(agent)).run().await?;
    Ok(())
}}
"#
    );

    let env = format!("{env_var}=your-api-key-here\n");
    (cargo, main, env)
}

fn generate_rag(name: &str, provider: &str) -> (String, String, String) {
    let (_, model_code, env_var) = provider_dep(provider);
    let dep = if provider == "gemini" {
        adk_rust_dep(&["agents", "models", "gemini", "runner", "sessions", "rag"])
    } else {
        adk_rust_dep(&["agents", "models", provider, "runner", "sessions", "rag"])
    };

    let cargo = format!(
        r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2024"

[dependencies]
{dep}
adk-rag = {{ version = "{ADK_VERSION}", features = ["gemini"] }}
tokio = {{ version = "1", features = ["full"] }}
dotenvy = "0.15"
anyhow = "1"
serde_json = "1"
"#
    );

    let main = format!(
        r#"use adk_rust::prelude::*;
use adk_rust::Launcher;
use adk_rag::{{
    Document, FixedSizeChunker, GeminiEmbeddingProvider, InMemoryVectorStore,
    RagConfig, RagPipeline, RagTool, Scope,
}};
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {{
    dotenvy::dotenv().ok();
    let api_key = std::env::var("{env_var}")?;
    let gemini_key = std::env::var("GOOGLE_API_KEY").unwrap_or_else(|_| api_key.clone());

    let pipeline = Arc::new(
        RagPipeline::builder()
            .config(RagConfig::default())
            .embedding_provider(Arc::new(GeminiEmbeddingProvider::new(&gemini_key)?))
            .vector_store(Arc::new(InMemoryVectorStore::new()))
            .chunker(Arc::new(FixedSizeChunker::new(256, 50)))
            .build()?,
    );

    pipeline.create_collection("docs").await?;
    // An application with one tenant ingests and searches the single-tenant scope.
    pipeline.scoped(Scope::single_tenant()).ingest("docs", &Document::new(
        "example",
        "ADK-Rust is a framework for building AI agents in Rust. \
         It supports multiple LLM providers, tool calling, RAG, and more.",
    )
    .with_source_uri("https://github.com/zavora-ai/adk-rust")
    .with_title("ADK-Rust")).await?;

    println!("Ingested documents. Ask questions about your knowledge base.\\n");

    {model_code}

    let agent = LlmAgentBuilder::new("{name}")
        .description("RAG-powered knowledge assistant")
        .instruction("Use the rag_search tool to find relevant documents before answering.")
        .model(Arc::new(model))
        .tool(Arc::new(RagTool::new(pipeline, "docs")))
        .build()?;

    Launcher::new(Arc::new(agent)).run().await?;
    Ok(())
}}
"#
    );

    let env =
        format!("{env_var}=your-api-key-here\nGOOGLE_API_KEY=your-gemini-key-for-embeddings\n");
    (cargo, main, env)
}

fn generate_api(name: &str, provider: &str) -> (String, String, String) {
    let (_, model_code, env_var) = provider_dep(provider);
    let dep = if provider == "gemini" {
        adk_rust_dep(&["agents", "models", "gemini", "runner", "sessions", "server"])
    } else {
        adk_rust_dep(&["agents", "models", provider, "runner", "sessions", "server"])
    };

    let cargo = format!(
        r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2024"

[dependencies]
{dep}
axum = "0.8"
tokio = {{ version = "1", features = ["full"] }}
dotenvy = "0.15"
anyhow = "1"
"#
    );

    let main = format!(
        r#"use adk_rust::prelude::*;
use adk_rust::server::{{ServerConfig, create_app}};
use adk_rust::session::InMemorySessionService;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {{
    dotenvy::dotenv().ok();
    let api_key = std::env::var("{env_var}")?;

    {model_code}

    let agent: Arc<dyn Agent> = Arc::new(
        LlmAgentBuilder::new("{name}")
            .description("REST API agent")
            .instruction("You are a helpful assistant accessible via REST API.")
            .model(Arc::new(model))
            .build()?,
    );

    let session_service = Arc::new(InMemorySessionService::new());

    let config = ServerConfig::new(
        Arc::new(adk_rust::SingleAgentLoader::new(agent)),
        session_service,
    );
    let app = create_app(config);

    let port = std::env::var("PORT").unwrap_or_else(|_| "8080".to_string());
    // Loopback by default. Set BIND_HOST=0.0.0.0 to expose this agent, and configure
    // authentication before you do: the run routes run agent and tool work — and incur its
    // cost — on behalf of whoever calls them.
    let host = std::env::var("BIND_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    let addr = format!("{{host}}:{{port}}");
    println!("ADK agent server running on http://{{addr}}");
    println!("  GET  /api/health                              — health check");
    println!("  POST /api/sessions                            — create a session (appName, userId)");
    println!("  POST /api/run/{name}/<user_id>/<session_id>   — send a message, SSE response");

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}}
"#
    );

    let env = format!("{env_var}=your-api-key-here\nPORT=8080\n");
    (cargo, main, env)
}

fn generate_a2a(name: &str, provider: &str, with_yaml: bool) -> (String, String, String) {
    let (_, model_code, env_var) = provider_dep(provider);
    let dep = adk_rust_dep(&["standard"]);

    let yaml_feature = if with_yaml {
        r#"
# Uncomment to enable YAML agent loading:
# adk-rust = { version = "...", features = ["standard", "yaml-agent"] }"#
    } else {
        ""
    };

    let cargo = format!(
        r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2024"

[dependencies]
{dep}
tokio = {{ version = "1", features = ["full"] }}
dotenvy = "0.15"
anyhow = "1"
{yaml_feature}"#
    );

    let yaml_commented_code = if with_yaml {
        format!(
            r#"
    // ── YAML agent loading (requires "yaml-agent" feature) ──────────────
    // To use the YAML agent definition instead of the Rust builder above,
    // enable the "yaml-agent" feature in Cargo.toml and replace the agent
    // creation with:
    //
    // use adk_rust::server::YamlAgentLoader;
    // let loader = YamlAgentLoader::from_dir("agents")?;
    // let agent = loader.load("{name}").await?;
    //
    // Then pass `agent` to A2aServer::builder().agent(agent).
    // The YAML definition is at: agents/{name}.yaml
    // ─────────────────────────────────────────────────────────────────────
"#
        )
    } else {
        String::new()
    };

    let main = format!(
        r#"use adk_rust::prelude::*;
use adk_rust::server::A2aServer;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {{
    dotenvy::dotenv().ok();
    let api_key = std::env::var("{env_var}")?;

    {model_code}

    let agent: Arc<dyn Agent> = Arc::new(
        LlmAgentBuilder::new("{name}")
            .description("An A2A-capable AI agent")
            .instruction("You are a helpful assistant exposed via the A2A protocol.")
            .model(Arc::new(model))
            .build()?,
    );
{yaml_commented_code}
    let port = std::env::var("PORT").unwrap_or_else(|_| "8080".to_string());
    // Loopback by default. Set BIND_HOST=0.0.0.0 to expose this agent, and configure
    // authentication before you do: the A2A JSON-RPC routes run agent and tool work — and
    // incur its cost — on behalf of whoever calls them.
    let host = std::env::var("BIND_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    let addr = format!("{{host}}:{{port}}");

    let server = A2aServer::builder()
        .agent(agent)
        .bind_addr(&addr)
        .build()?;

    println!("A2A agent server running on http://{{addr}}");
    println!("  GET  /.well-known/agent-card.json — A2A v1 agent card");
    println!("  GET  /.well-known/agent.json      — A2A 0.3 agent card");
    println!("  POST /a2a/v1                      — A2A v1 JSON-RPC (header A2A-Version: 1.0)");
    println!("  POST /a2a, POST /a2a/stream       — A2A 0.3 JSON-RPC");

    server.serve().await?;
    Ok(())
}}
"#
    );

    let env = format!("{env_var}=your-api-key-here\nPORT=8080\n");
    (cargo, main, env)
}

fn generate_managed_agents(name: &str, provider: &str) -> (String, String, String) {
    match provider {
        "anthropic" => generate_managed_agents_anthropic(name),
        // Future providers:
        // "adk-rust-enterprise" => generate_managed_agents_enterprise(name),
        // "google" => generate_managed_agents_google(name),
        _ => {
            // Default to anthropic for now; future: adk-rust-enterprise
            generate_managed_agents_anthropic(name)
        }
    }
}

fn generate_managed_agents_anthropic(name: &str) -> (String, String, String) {
    let cargo = format!(
        r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2024"

[dependencies]
adk-anthropic = {{ version = "{ADK_VERSION}", features = ["managed-agents"] }}
tokio = {{ version = "1", features = ["full"] }}
futures = "0.3"
serde_json = "1"
dotenvy = "0.15"
"#
    );

    let main = format!(
        r#"//! {name} — Anthropic Managed Agents session
//!
//! Creates an agent, environment, session, sends a message, and streams the response.

use adk_anthropic::managed_agents::{{
    CreateAgentParams, CreateEnvironmentParams, CreateSessionParams,
    ManagedAgentsClient, SessionEvent, ToolConfig, UserEvent,
}};
use futures::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {{
    dotenvy::dotenv().ok();

    let client = ManagedAgentsClient::from_env()?;
    println!("✓ Connected to Anthropic Managed Agents API");

    // Create an agent
    let agent = client
        .create_agent(CreateAgentParams {{
            name: "{name}".to_string(),
            model: serde_json::json!("claude-sonnet-5-5"),
            system: Some("You are a helpful assistant. Be concise.".to_string()),
            description: None,
            tools: vec![ToolConfig::agent_toolset()],
            mcp_servers: vec![],
            skills: vec![],
            multiagent: None,
            metadata: None,
        }})
        .await?;
    println!("✓ Agent created: {{}}", agent.id);

    // Create a cloud environment
    let env = client
        .create_environment(CreateEnvironmentParams::cloud("{name}-env"))
        .await?;
    println!("✓ Environment created: {{}}", env.id);

    // Create a session
    let session = client
        .create_session(CreateSessionParams::new(&agent.id, &env.id))
        .await?;
    println!("✓ Session created: {{}}", session.id);

    // Open stream first, then send message
    let mut stream = client.stream_events(&session.id).await?;

    client
        .send_event(&session.id, UserEvent::message("Hello! Tell me a fun fact."))
        .await?;
    println!("→ Message sent\\n");

    // Stream the response
    while let Some(event) = stream.next().await {{
        match event? {{
            SessionEvent::AgentMessage {{ content, .. }} => {{
                if let Some(blocks) = content.as_array() {{
                    for block in blocks {{
                        if let Some(text) = block.get("text").and_then(|t| t.as_str()) {{
                            print!("{{text}}");
                        }}
                    }}
                }}
            }}
            SessionEvent::StatusIdle {{ .. }} => {{
                println!("\\n\\n✓ Done");
                break;
            }}
            _ => {{}}
        }}
    }}

    // Cleanup
    client.archive_session(&session.id).await?;
    let _ = client.archive_agent(&agent.id).await;
    let _ = client.archive_environment(&env.id).await;

    Ok(())
}}
"#
    );

    let env = "ANTHROPIC_API_KEY=sk-ant-api03-your-key-here\n".to_string();
    (cargo, main, env)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deploy_args(argv: &[&str]) -> AdkCommand {
        let mut full = vec!["cargo", "adk", "deploy"];
        full.extend_from_slice(argv);
        match Cargo::try_parse_from(full).expect("argv parses").command {
            CargoSubcommand::Adk(cli) => cli.command,
        }
    }

    #[test]
    fn deploy_defaults_to_the_platform_and_takes_a_target() {
        let AdkCommand::Deploy { target, plan, manifest, .. } = deploy_args(&[]) else {
            panic!("not deploy");
        };
        assert_eq!(
            (target, plan, manifest),
            (TargetName::Platform, false, PathBuf::from("adk-deploy.toml"))
        );
        let AdkCommand::Deploy { target, plan, image, .. } =
            deploy_args(&["--target", "container", "--plan", "--image", "demo:1"])
        else {
            panic!("not deploy");
        };
        assert_eq!((target, plan, image.as_deref()), (TargetName::Container, true, Some("demo:1")));
        assert!(
            Cargo::try_parse_from([
                "cargo",
                "adk",
                "deploy",
                "--target",
                "container",
                "--plan",
                "--status",
                "x"
            ])
            .is_err(),
            "--plan and --status are exclusive"
        );
        assert!(Cargo::try_parse_from(["cargo", "adk", "deploy", "--target", "nowhere"]).is_err());
    }

    fn target_manifest(extra: &str) -> adk_deploy::DeploymentManifest {
        toml::from_str(&format!(
            "[agent]\nname = \"demo\"\nbinary = \"demo\"\nversion = \"0.2.0\"\n\n[[services]]\nname = \"sessions\"\nkind = \"in-memory\"\n{extra}"
        ))
        .unwrap()
    }

    #[test]
    fn the_image_comes_from_the_flag_then_the_target_table_then_the_default() {
        let dir = Path::new(".");
        let plain = target_manifest("");
        assert_eq!(
            resolve_image(TargetName::Container, Some("flag:1".into()), dir, &plain).unwrap(),
            "flag:1"
        );
        assert_eq!(resolve_image(TargetName::Container, None, dir, &plain).unwrap(), "demo:0.2.0");
        let configured = target_manifest("[targets.agent-engine]\nimage = \"gcr.io/p/demo:7\"\n");
        assert_eq!(
            resolve_image(TargetName::AgentEngine, None, dir, &configured).unwrap(),
            "gcr.io/p/demo:7"
        );
        assert!(
            resolve_image(TargetName::AgentEngine, None, dir, &plain)
                .unwrap_err()
                .contains("--target agent-engine needs a container image")
        );
    }

    #[tokio::test]
    async fn target_plan_writes_the_container_files() {
        let project = tempfile::tempdir().unwrap();
        let manifest_path = project.path().join("adk-deploy.toml");
        fs::write(
            &manifest_path,
            "[agent]\nname = \"demo\"\nbinary = \"demo\"\n\n[[services]]\nname = \"sessions\"\nkind = \"in-memory\"\n",
        )
        .unwrap();
        run_target(TargetName::Container, &manifest_path, None, TargetAction::Plan).await.unwrap();
        let out = project.path().join(".adk-deploy/container");
        for file in ["Dockerfile", "Dockerfile.dockerignore", "compose.yaml", "kubernetes.yaml"] {
            assert!(out.join(file).is_file(), "{file}");
        }
        let compose = fs::read_to_string(out.join("compose.yaml")).unwrap();
        assert!(compose.contains("image: \"demo:0.1.0\""), "{compose}");
    }

    #[cfg(not(feature = "aws"))]
    #[tokio::test]
    async fn a_target_compiled_out_names_the_feature_to_enable() {
        let error = build_target(TargetName::EcsExpress, Path::new("."), &target_manifest(""))
            .await
            .err()
            .unwrap();
        assert_eq!(
            error,
            "--target ecs-express needs cargo-adk built with the `aws` feature: cargo install cargo-adk --features aws"
        );
    }

    #[tokio::test]
    async fn target_plan_refuses_a_manifest_that_breaks_a_guarantee() {
        let project = tempfile::tempdir().unwrap();
        let manifest_path = project.path().join("adk-deploy.toml");
        fs::write(&manifest_path, "[agent]\nname = \"demo\"\nbinary = \"demo\"\n").unwrap();
        let error = run_target(TargetName::Container, &manifest_path, None, TargetAction::Plan)
            .await
            .unwrap_err();
        assert!(error.contains("declare the session store"), "{error}");
        assert!(!project.path().join(".adk-deploy").exists());
    }

    #[test]
    fn bench_accepts_no_task_quality_suite() {
        // The τ²-bench and BFCL adapters do not run a model, so no flag selects them.
        let parsed = Cargo::try_parse_from(["cargo", "adk", "bench", "--suite", "tau2"]);
        assert!(parsed.is_err(), "`--suite` must not be accepted");
        assert!(Cargo::try_parse_from(["cargo", "adk", "bench", "--dry-run"]).is_ok());
    }

    fn assert_current_template(cargo_toml: &str) {
        assert!(
            cargo_toml.contains(&format!(r#"version = "{ADK_VERSION}""#)),
            "template must use the cargo-adk package version"
        );
        assert!(
            !cargo_toml.contains("0.4") && !cargo_toml.contains("standard"),
            "template should not use stale versions or the heavy standard preset"
        );
    }

    #[test]
    fn the_addon_listing_names_every_registered_addon() {
        let listed: Vec<&str> = get_builtin_addons().iter().map(|addon| addon.name).collect();
        let registered: Vec<&str> =
            TemplateRegistry::builtin().capability_addons.iter().map(|addon| addon.name).collect();
        assert_eq!(listed, registered);
        assert!(listed.contains(&"docker"));
    }

    #[test]
    fn basic_templates_use_current_lean_dependencies() {
        for provider in ["gemini", "openai", "anthropic"] {
            let (cargo_toml, _, _) = generate_basic("assistant", provider);
            assert_current_template(&cargo_toml);
            assert!(cargo_toml.contains("default-features = false"));
        }
    }

    #[test]
    fn tool_template_uses_schemars_one_and_current_adk_tool() {
        let (cargo_toml, _, _) = generate_tools("toolbox", "gemini");
        assert_current_template(&cargo_toml);
        assert!(cargo_toml.contains(&format!(r#"adk-tool = "{ADK_VERSION}""#)));
        assert!(cargo_toml.contains(r#"schemars = "1""#));
    }

    #[test]
    fn rag_and_api_templates_use_current_versions() {
        for generator in [generate_rag, generate_api] {
            let (cargo_toml, _, _) = generator("assistant", "gemini");
            assert_current_template(&cargo_toml);
        }
    }

    #[test]
    fn server_banners_name_only_routes_the_server_serves() {
        // `create_app` serves the REST API under `/api`; A2aServer adds the A2A v1 and 0.3 routes.
        let (_, api_main, _) = generate_api("assistant", "anthropic");
        for route in ["GET  /api/health", "POST /api/sessions", "POST /api/run/assistant/"] {
            assert!(api_main.contains(route), "api banner misses `{route}`:\n{api_main}");
        }
        let (_, a2a_main, _) = generate_a2a("assistant", "anthropic", false);
        for route in [
            "GET  /.well-known/agent-card.json",
            "GET  /.well-known/agent.json",
            "POST /a2a/v1",
            "POST /a2a, POST /a2a/stream",
        ] {
            assert!(a2a_main.contains(route), "a2a banner misses `{route}`:\n{a2a_main}");
        }
        for main_rs in [&api_main, &a2a_main] {
            for absent in ["/chat", "GET  /health", "/jsonrpc"] {
                assert!(!main_rs.contains(absent), "banner names `{absent}`, which 404s");
            }
        }
        let api = get_builtin_templates().into_iter().find(|t| t.name == "api").unwrap();
        assert!(!api.description.contains("/chat"), "{}", api.description);
    }

    #[test]
    fn version_is_printed_as_a_cargo_subcommand_and_as_the_binary() {
        for argv in [&["cargo", "adk", "--version"][..], &["cargo-adk", "--version"]] {
            let shown = Cargo::try_parse_from(argv).map(|_| ()).unwrap_err();
            assert_eq!(shown.kind(), clap::error::ErrorKind::DisplayVersion, "{argv:?}");
            assert_eq!(shown.to_string(), format!("cargo-adk {ADK_VERSION}\n"), "{argv:?}");
        }
    }

    /// `cargo adk new <name> --provider <provider>` in a fresh directory: the error, and
    /// whether anything was written.
    fn refused(name: &str, template: &str, provider: &str, dry_run: bool) -> (String, bool) {
        let dir = tempfile::tempdir().unwrap();
        let out = Some(dir.path());
        let error =
            create_project(name, template, provider, None, out, false, false, &[], None, dry_run)
                .unwrap_err();
        (error, fs::read_dir(dir.path()).unwrap().next().is_some())
    }

    #[test]
    fn a_name_cargo_refuses_is_refused_before_anything_is_written() {
        for (name, problem) in [
            ("", "it is empty"),
            ("1agent", "it starts with a digit"),
            ("my agent", "it contains ' '"),
            ("my.agent", "it contains '.'"),
            ("../escape", "it contains '.'"),
            ("a/b", "it contains '/'"),
            ("-agent", "it starts with '-'"),
            ("fn", "it is a reserved word in Rust"),
            ("test", "it is a reserved word in Rust"),
            ("deps", "it is one of cargo's build directory names"),
        ] {
            for template in ["basic", "managed-agents"] {
                for dry_run in [false, true] {
                    let provider = default_provider_for(template, None);
                    let (error, wrote) = refused(name, template, &provider, dry_run);
                    let expected = format!("invalid project name '{name}': {problem}. ");
                    assert!(error.starts_with(&expected), "{name:?}, {template}: {error}");
                    assert!(!wrote, "{name:?} wrote files");
                }
            }
        }
        for name in ["my-agent", "my_agent", "_agent", "agent2", "Agent", "a", "tests"] {
            assert_eq!(check_project_name(name), Ok(()), "{name}");
        }
    }

    #[test]
    fn an_unknown_provider_is_named_as_one_with_the_supported_ones() {
        for template in ["basic", "managed-agents"] {
            let (error, wrote) = refused("my-agent", template, "claude", false);
            let expected = "unknown provider 'claude'. Supported: gemini, openai, anthropic, ";
            assert!(error.starts_with(expected), "{template}: {error}");
            assert!(!wrote);
        }
    }

    #[cfg(feature = "bench")]
    #[test]
    fn an_external_harness_calls_the_model_the_run_measured() {
        for name in ["simple_tool_call", "multi_agent_delegation"] {
            let json = external_workload(name, "gemini-4-hydrogen", Some(name)).unwrap();
            let workload: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert_eq!(
                (&workload["name"], &workload["model"]),
                (&name.into(), &"gemini-4-hydrogen".into())
            );
        }
        assert!(
            external_workload("unknown", "gemini-4-hydrogen", None)
                .unwrap_err()
                .contains("'unknown'")
        );
    }

    #[cfg(feature = "bench")]
    #[test]
    fn an_external_harness_runs_the_workload_file_the_run_measured() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("mine.json");
        let mut own = adk_bench::builtin_workloads().remove(0);
        own.name = "my-own-workload".to_string();
        std::fs::write(&path, serde_json::to_string(&own).unwrap()).unwrap();

        let json =
            external_workload("my-own-workload", "gemini-4-hydrogen", path.to_str()).unwrap();

        own.model = "gemini-4-hydrogen".to_string();
        let sent: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(sent, serde_json::to_value(&own).unwrap());
    }

    #[test]
    fn create_project_with_output_dir() {
        let tmp = std::env::temp_dir().join("cargo-adk-test-output-dir");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let result = create_project(
            "test-agent",
            "basic",
            "gemini",
            None,
            Some(&tmp),
            false,
            false,
            &[],
            None,
            false,
        );
        assert!(result.is_ok());
        assert!(tmp.join("test-agent/Cargo.toml").exists());
        assert!(tmp.join("test-agent/src/main.rs").exists());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn create_project_with_yaml() {
        let tmp = std::env::temp_dir().join("cargo-adk-test-yaml");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let result = create_project(
            "yaml-agent",
            "tools",
            "gemini",
            None,
            Some(&tmp),
            false,
            true,
            &[],
            None,
            false,
        );
        assert!(result.is_ok());
        assert!(tmp.join("yaml-agent/agents/yaml-agent.yaml").exists());

        let yaml_content =
            fs::read_to_string(tmp.join("yaml-agent/agents/yaml-agent.yaml")).unwrap();
        assert!(yaml_content.contains("name: yaml-agent"));
        assert!(yaml_content.contains("provider: gemini"));
        assert!(
            yaml_content.contains(&format!("model_id: {}", adk_model::catalog::GEMINI_DEFAULT))
        );
        assert!(yaml_content.contains("- name: greet"));
        // The YAML loader never reads `config`, and the default Gemini model ignores temperature.
        assert!(!yaml_content.contains("temperature"), "{yaml_content}");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn create_project_json_output() {
        let tmp = std::env::temp_dir().join("cargo-adk-test-json");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        // json_output just changes what's printed, project is still created
        let result = create_project(
            "json-agent",
            "basic",
            "gemini",
            None,
            Some(&tmp),
            true,
            false,
            &[],
            None,
            false,
        );
        assert!(result.is_ok());
        assert!(tmp.join("json-agent/Cargo.toml").exists());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn templates_json_output() {
        let templates = get_builtin_templates();
        assert_eq!(templates.len(), 7);
        assert_eq!(templates[0].name, "basic");
        assert_eq!(templates[1].name, "tools");
        assert_eq!(templates[2].name, "rag");
        assert_eq!(templates[3].name, "api");
        assert_eq!(templates[4].name, "openai");
        assert!(templates[4].description.contains(adk_model::catalog::OPENAI_DEFAULT));
        assert_eq!(templates[5].name, "a2a");
        assert_eq!(templates[6].name, "managed-agents");
    }

    #[test]
    fn yaml_generation_providers() {
        use adk_model::catalog::{ANTHROPIC_DEFAULT, GEMINI_DEFAULT, OPENAI_DEFAULT};

        let gemini_yaml = generate_yaml_definition("test", "gemini", "basic", None);
        assert!(gemini_yaml.contains(&format!("model_id: {GEMINI_DEFAULT}")));

        let openai_yaml = generate_yaml_definition("test", "openai", "basic", None);
        assert!(openai_yaml.contains(&format!("model_id: {OPENAI_DEFAULT}")));

        let anthropic_yaml = generate_yaml_definition("test", "anthropic", "basic", None);
        assert!(anthropic_yaml.contains(&format!("model_id: {ANTHROPIC_DEFAULT}")));
    }

    #[test]
    fn generated_main_uses_the_catalog_defaults() {
        use adk_model::catalog::{ANTHROPIC_DEFAULT, GEMINI_DEFAULT, OPENAI_DEFAULT};

        for (provider, model) in [
            ("gemini", GEMINI_DEFAULT),
            ("openai", OPENAI_DEFAULT),
            ("anthropic", ANTHROPIC_DEFAULT),
        ] {
            let (_, main_rs, _) = generate_basic("assistant", provider);
            assert!(
                main_rs.contains(&format!("(&api_key, \"{model}\")")),
                "{provider}:\n{main_rs}"
            );
        }
    }

    #[test]
    fn yaml_generation_tools_template() {
        let yaml = generate_yaml_definition("my-agent", "gemini", "tools", None);
        assert!(yaml.contains("- name: greet"));
    }

    #[test]
    fn deployment_scoped_provider_requires_model_override() {
        let tmp = std::env::temp_dir().join("cargo-adk-test-explicit-model");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let error = create_project_composable(
            "azure-agent",
            "llm",
            "azure-ai",
            None,
            Some(&tmp),
            false,
            false,
            &[],
            None,
            false,
        )
        .expect_err("deployment-scoped provider must not guess a model");
        assert!(error.contains("pass --model"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn yaml_uses_exact_model_override() {
        let yaml = generate_yaml_definition(
            "my-agent",
            "azure-ai",
            "llm",
            Some("my-production-deployment"),
        );
        assert!(yaml.contains("model_id: my-production-deployment"));
    }

    #[test]
    fn bundle_has_no_dot_slash_prefix() {
        let tmp = std::env::temp_dir().join("cargo-adk-test-bundle");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let manifest_path = tmp.join("adk-deploy.toml");
        fs::write(&manifest_path, b"[agent]\nname = \"test\"\nbinary = \"test\"\n").unwrap();

        let binary_path = tmp.join("test-binary");
        fs::write(&binary_path, b"fake-binary-content").unwrap();

        let bundle_path = tmp.join("test-bundle.tar.gz");
        create_bundle(&bundle_path, &manifest_path, &binary_path, "test-binary").unwrap();

        let file = fs::File::open(&bundle_path).unwrap();
        let decoder = flate2::read::GzDecoder::new(file);
        let mut archive = tar::Archive::new(decoder);

        let mut paths: Vec<String> = Vec::new();
        for entry in archive.entries().unwrap() {
            let entry = entry.unwrap();
            paths.push(entry.path().unwrap().to_string_lossy().to_string());
        }

        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], "adk-deploy.toml");
        assert_eq!(paths[1], "bin/test-binary");

        for path in &paths {
            assert!(!path.starts_with("./"), "path should not start with ./: {path}");
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a2a_template_uses_current_version_and_standard_features() {
        let (cargo_toml, main_rs, _env) = generate_a2a("test-agent", "gemini", false);

        // Verify current version is used
        assert!(
            cargo_toml.contains(&format!(r#"version = "{ADK_VERSION}""#)),
            "a2a template must use the current cargo-adk package version"
        );

        // Verify standard features are included
        assert!(
            cargo_toml.contains(r#"features = ["standard"]"#),
            "a2a template must use the standard feature preset"
        );

        // Verify main.rs references A2aServer
        assert!(main_rs.contains("A2aServer"), "a2a template main.rs must use A2aServer");
    }

    // ── Property-Based Tests ────────────────────────────────────────────────

    mod property_tests {
        use super::*;
        use proptest::prelude::*;

        /// Generate valid project names: alphanumeric with hyphens, 1-64 chars.
        fn arb_project_name() -> impl Strategy<Value = String> {
            "[a-z][a-z0-9-]{0,63}"
                .prop_filter("must not end with hyphen", |s| !s.ends_with('-') && !s.contains("--"))
                .prop_filter("must not be reserved", |s| check_project_name(s).is_ok())
        }

        /// Generate a supported provider.
        fn arb_provider() -> impl Strategy<Value = &'static str> {
            prop_oneof![Just("gemini"), Just("openai"), Just("anthropic"),]
        }

        // **Feature: a2a-simple-scaffolding, Property 1: Template Generation Completeness**
        // *For any* valid project name (alphanumeric with hyphens, 1-64 chars) and
        // supported provider (gemini, openai, anthropic), the `a2a` template SHALL
        // generate a project containing Cargo.toml, src/main.rs, .env.example, and
        // .gitignore files, and the Cargo.toml SHALL enable the `server` and
        // `sessions` features (the a2a-server composition).
        // **Validates: Requirements 1.1, 1.2, 1.4**
        proptest! {
            #![proptest_config(ProptestConfig::with_cases(100))]

            #[test]
            fn prop_a2a_template_generation_completeness(
                name in arb_project_name(),
                provider in arb_provider(),
            ) {
                let tmp = std::env::temp_dir().join(format!("cargo-adk-prop-{name}"));
                let _ = fs::remove_dir_all(&tmp);
                fs::create_dir_all(&tmp).unwrap();

                let result = create_project(&name, "a2a", provider, None, Some(&tmp), false, false, &[], None, false);
                prop_assert!(result.is_ok(), "create_project failed for name={name}, provider={provider}: {:?}", result.err());

                let project_path = tmp.join(&name);

                // All required files must exist
                prop_assert!(
                    project_path.join("Cargo.toml").exists(),
                    "Cargo.toml missing for name={name}"
                );
                prop_assert!(
                    project_path.join("src/main.rs").exists(),
                    "src/main.rs missing for name={name}"
                );
                prop_assert!(
                    project_path.join(".env.example").exists(),
                    ".env.example missing for name={name}"
                );
                prop_assert!(
                    project_path.join(".gitignore").exists(),
                    ".gitignore missing for name={name}"
                );

                // The README names the pattern, not only the `llm` template it builds on
                let readme = fs::read_to_string(project_path.join("README.md")).unwrap();
                prop_assert!(
                    readme.contains("- **Template**: `a2a-server` (")
                        && readme.contains("built on the `llm` template"),
                    "README does not name the a2a-server pattern for name={name}:\n{readme}"
                );

                // Cargo.toml must enable the server + sessions features
                let cargo_content = fs::read_to_string(project_path.join("Cargo.toml")).unwrap();
                prop_assert!(
                    cargo_content.contains(r#""server""#) && cargo_content.contains(r#""sessions""#),
                    "Cargo.toml missing server/sessions features for name={name}"
                );

                // Cargo.toml must contain the current version
                prop_assert!(
                    cargo_content.contains(&format!(r#"version = "{ADK_VERSION}""#)),
                    "Cargo.toml missing current version for name={name}"
                );

                // main.rs must reference A2aServer
                let main_content = fs::read_to_string(project_path.join("src/main.rs")).unwrap();
                prop_assert!(
                    main_content.contains("A2aServer"),
                    "main.rs missing A2aServer reference for name={name}"
                );

                // Clean up
                let _ = fs::remove_dir_all(&tmp);
            }
        }
    }
}

# Benchmarks

`cargo adk bench` measures ADK-Rust's framework overhead against a live Gemini model, and can run
other agent frameworks on the same workload for comparison. Results depend on the model, the
network, the machine, and the workload, so this page describes how to produce and read them
rather than publishing fixed numbers. The [Benchmarking](../tools/benchmarking.md) guide is the
full CLI reference.

> **Note:** `adk-bench` is **Experimental** ([STABILITY.md](https://github.com/zavora-ai/adk-rust/blob/main/STABILITY.md)): its `tau2` and `bfcl`
> adapters are placeholders.

## Output

The `table` format reports, per workload, the mean, P95, minimum, maximum, and CV of the cold
start and the agent loop overhead, with the ADK, Rust, and OS versions of the run; `json` and
`markdown` carry the same measurements.

## How to Reproduce

```bash
# The bench subcommand is behind cargo-adk's `bench` feature
cargo install cargo-adk --features bench

# Estimate the cost without calling the model
cargo adk bench --dry-run

# Run all built-in workloads
cargo adk bench

# Run a specific workload
cargo adk bench --workload simple_tool_call

# Save results as the regression baseline (.bench-baseline.json)
cargo adk bench --save-baseline

# Compare against the baseline; 0.10 allows a 10% relative degradation
cargo adk bench --check-regression --tolerance 0.10

# Output as JSON for CI
cargo adk bench --format json --output results.json

# Run the Gemini Python SDK and LangGraph harnesses on the same workload
cargo adk bench --workload simple_tool_call --external-config adk-bench/harnesses/external-frameworks.json
```

Requirements:
- `GOOGLE_API_KEY` environment variable set
- Network access to the Gemini API
- For cross-framework comparison: Python 3 with the packages the harnesses in
  `adk-bench/harnesses` import (`google-genai`, `langgraph`, `langchain-google-genai`,
  `langchain-core`), run from the repository root

## Methodology

### Test Environment

- Model: `--model`, default `gemini-helium`
- Model calls use temperature 0, `top_p` 1.0, and seed 42 (`DeterministicConfig`), less the sampling
  parameters the model's capability row refuses or ignores: the default `gemini-helium` gets the seed
  alone
- `--runs` measurement iterations (default 5) after `--warmup` iterations (default 3), which
  are discarded

### Overhead Isolation

Each model call is timed by an instrumented model wrapper, from the request to the last streamed
chunk. Framework overhead is the turn time minus the time spent waiting for the model, per model
call:

```
loop_overhead = (total_turn_time - sum(llm_round_trip_times)) / llm_calls
```

Tool execution, including the simulated latency of a workload's tools, is part of the overhead.

### What the Metrics Mean

| Metric | Definition | Why It Matters |
|--------|------------|----------------|
| Cold start | Time from creating the model to the first model call, in a running process | The setup an agent does before its first request; process launch is not included |
| Loop overhead | Turn time not spent waiting for the model, per model call | Compounds over multi-step agents |
| CV | Coefficient of variation (std_dev / mean × 100) | Measurement stability — lower = more reliable; a high CV is logged as a warning |

### Deterministic Configuration

The built-in workloads define their tools with fixed responses and simulated latency, so a run
does no tool I/O. The external harnesses receive the same workload JSON file.

### Comparing Frameworks

An external harness runs in its own process, once per benchmark, while ADK-Rust's figures come
from `--runs` iterations in the `cargo adk bench` process.

| Metric | Comparable | Why |
|--------|------------|-----|
| Loop overhead (mean) | Yes | Both sides report the turn time outside model calls, simulated tool latency included, per model call |
| Loop overhead (P95) | No | A harness measures one turn, so its P95 is that turn |
| Cold start | No | A harness reports process spawn to the first model call, which includes the interpreter and imports; ADK-Rust reports setup inside a running process, after the warm-up runs |
| Peak RSS | No | A harness reports the peak of its whole process; ADK-Rust samples the process that also hosts the benchmark runner, during the measurement phase |

The Gemini SDK harness has no agent framework: its overhead is the harness's own tool loop.

### Limitations

- Results depend on network conditions and Gemini API load
- Free-tier Gemini quotas limit how many runs complete in a minute

## Tracking Regressions

Use benchmarks in CI to catch performance regressions:

```bash
# In a CI pipeline, after restoring .bench-baseline.json
cargo adk bench --check-regression --tolerance 0.10

# Exit code 2 if any metric regressed by more than 10%
```

The baseline is `.bench-baseline.json` in the current directory and can be committed to the
repository. Without a baseline file the check is skipped.

## Further Reading

- [Benchmarking Tool Guide](../tools/benchmarking.md) — CLI reference and configuration
- [ROADMAP.md](https://github.com/zavora-ai/adk-rust/blob/main/ROADMAP.md) — Performance targets for future releases
- `adk-bench/README.md` — Full benchmark framework documentation

---

**Previous**: [← Evaluation](evaluation.md) | **Next**: [Access Control →](../security/access-control.md)

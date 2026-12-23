"""Shared pieces of the External Benchmark Protocol (EBP) harnesses.

Each harness runs one turn of the workload in a fresh process and prints one JSON object.
Loop overhead has adk-bench's definition: the turn's time less the time spent in model calls,
divided by the number of model calls. A tool's simulated latency counts as overhead, as it does
on the Rust side.
"""

import json
import os
import sys
import time


def load_workload(script):
    """The workload JSON adk-bench passes as the last argument."""
    if len(sys.argv) < 2:
        sys.exit(f"Usage: {script} <workload.json>")
    with open(sys.argv[-1]) as f:
        return json.load(f)


def require_api_key():
    """The Gemini key, or an exit with the variable to set."""
    return os.environ.get("GOOGLE_API_KEY") or sys.exit("Error: GOOGLE_API_KEY not set")


def simulate_latency(tool_def):
    """Waits as long as the workload says the tool takes."""
    time.sleep(tool_def.get("simulatedLatencyMs", 0) / 1000.0)


def overhead_per_call_us(turn_ns, model_calls_ns):
    """The turn's time outside its model calls, per model call, in microseconds."""
    outside_ns = max(0, turn_ns - sum(model_calls_ns))
    return outside_ns // max(1, len(model_calls_ns)) // 1000


def peak_rss_bytes():
    """The process's peak resident set size; None where `resource` is missing."""
    try:
        import resource
    except ImportError:
        return None
    peak = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    # macOS reports bytes, Linux kibibytes.
    return peak if sys.platform == "darwin" else peak * 1024


def print_metrics(framework, first_call_epoch_ns, turn_ns, model_calls_ns):
    """Prints the EBP result of one turn."""
    if not model_calls_ns:
        sys.exit(f"Error: {framework} finished the turn without calling the model")
    started_ns = int(os.environ.get("BENCH_START_EPOCH_NS", "0"))
    overhead_us = overhead_per_call_us(turn_ns, model_calls_ns)
    print(json.dumps({
        "framework": framework,
        "cold_start_us": max(0, first_call_epoch_ns - started_ns) // 1000 if started_ns else 0,
        "first_llm_call_epoch_ns": first_call_epoch_ns,
        # One turn is one measurement, so every statistic is that measurement.
        "loop_overhead": {
            "min_us": overhead_us,
            "max_us": overhead_us,
            "mean_us": overhead_us,
            "median_us": overhead_us,
            "p95_us": overhead_us,
            "p99_us": overhead_us,
            "count": 1,
        },
        "peak_rss_bytes": peak_rss_bytes(),
        "throughput_agents_per_sec": None,
        "token_overhead": None,
    }))

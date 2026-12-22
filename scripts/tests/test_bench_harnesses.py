"""Tests for adk-bench/harnesses, with stand-ins for the frameworks they drive."""

import contextlib
import io
import json
import os
import sys
import tempfile
import time
import types
import unittest
import uuid
from pathlib import Path
from unittest import mock

HARNESSES = Path(__file__).resolve().parents[2] / "adk-bench" / "harnesses"
MODEL_SECONDS = 0.2
TOOL_SECONDS = 0.01


def module(name, **attributes):
    stand_in = types.ModuleType(name)
    stand_in.__dict__.update(attributes)
    return stand_in


def run_harness(name, modules):
    """The EBP result `name` prints for the bundled workload, `modules` standing in."""
    argv = [f"{name}.py", str(HARNESSES / "simple_tool_call.json")]
    environment = {"GOOGLE_API_KEY": "test", "BENCH_START_EPOCH_NS": str(time.time_ns())}
    out = io.StringIO()
    with (
        mock.patch.object(sys, "argv", argv),
        mock.patch.object(sys, "path", [str(HARNESSES), *sys.path]),
        mock.patch.object(sys, "dont_write_bytecode", True),
        mock.patch.dict(sys.modules, modules),
        mock.patch.dict(os.environ, environment),
        contextlib.redirect_stdout(out),
    ):
        source = (HARNESSES / f"{name}.py").read_text(encoding="utf-8")
        exec(compile(source, name, "exec"), {"__name__": "__main__"})
    return json.loads(out.getvalue())


class LangGraphHarness(unittest.TestCase):
    def test_model_time_is_not_overhead(self):
        """A turn is mostly the model answering; none of that is the framework's overhead."""

        def create_react_agent(model, tools, **_):
            def invoke(_input, config=None):
                callbacks = (config or {}).get("callbacks", [])
                for call in range(2):
                    run_id = uuid.uuid4()
                    for callback in callbacks:
                        callback.on_chat_model_start({}, [], run_id=run_id)
                    time.sleep(MODEL_SECONDS)
                    for callback in callbacks:
                        callback.on_llm_end(None, run_id=run_id)
                    if call == 0:
                        tools[0](city="San Francisco")
                ai = types.SimpleNamespace(type="ai")
                return {"messages": [ai, types.SimpleNamespace(type="tool"), ai]}

            return types.SimpleNamespace(invoke=invoke)

        structured_tool = types.SimpleNamespace(from_function=lambda func, **_: func)
        result = run_harness(
            "bench_langgraph",
            {
                "langchain_core": module("langchain_core"),
                "langchain_core.callbacks": module("callbacks", BaseCallbackHandler=object),
                "langchain_core.tools": module("tools", StructuredTool=structured_tool),
                "langchain_google_genai": module("genai", ChatGoogleGenerativeAI=mock.Mock()),
                "langgraph": module("langgraph"),
                "langgraph.prebuilt": module("prebuilt", create_react_agent=create_react_agent),
            },
        )
        mean_us = result["loop_overhead"]["mean_us"]
        # The tool's latency counts, halved because it is spread over the two model calls.
        self.assertGreaterEqual(mean_us, TOOL_SECONDS * 1e6 / 2)
        self.assertLess(mean_us, MODEL_SECONDS * 1e6 / 2)
        self.assertEqual(result["loop_overhead"]["count"], 1)


class OverheadPerCall(unittest.TestCase):
    def setUp(self):
        with (
            mock.patch.object(sys, "path", [str(HARNESSES), *sys.path]),
            mock.patch.object(sys, "dont_write_bytecode", True),
        ):
            import ebp
        self.ebp = ebp

    def test_is_the_turn_less_its_model_calls_spread_over_them(self):
        self.assertEqual(self.ebp.overhead_per_call_us(2_012_000_000, [1_000_000_000] * 2), 6_000)

    def test_a_turn_without_a_model_call_is_refused(self):
        with self.assertRaises(SystemExit):
            self.ebp.print_metrics("none", 0, 1_000, [])


if __name__ == "__main__":
    unittest.main()

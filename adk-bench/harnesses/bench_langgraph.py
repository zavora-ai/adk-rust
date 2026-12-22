#!/usr/bin/env python3
"""
External Benchmark Protocol (EBP) harness for LangGraph with Gemini.

Runs the workload once on LangGraph's prebuilt ReAct agent. A LangChain callback times each
model call, so the reported overhead leaves the model's response time out, as adk-bench does
for ADK-Rust.

Usage:
    python3 bench_langgraph.py <workload.json>

Requires:
    - GOOGLE_API_KEY environment variable
    - BENCH_START_EPOCH_NS environment variable (injected by adk-bench)
    - pip install langgraph langchain-google-genai langchain-core
"""

import json
import time

import ebp


def main():
    workload = ebp.load_workload("bench_langgraph.py")
    api_key = ebp.require_api_key()

    from langchain_core.callbacks import BaseCallbackHandler
    from langchain_core.tools import StructuredTool
    from langchain_google_genai import ChatGoogleGenerativeAI
    from langgraph.prebuilt import create_react_agent

    class ModelTimer(BaseCallbackHandler):
        """Times each model call from the request to the complete response."""

        def __init__(self):
            self.first_call_epoch_ns = 0
            self.calls_ns = []
            self._started = {}

        def on_chat_model_start(self, serialized, messages, *, run_id, **kwargs):
            self.first_call_epoch_ns = self.first_call_epoch_ns or time.time_ns()
            self._started[run_id] = time.perf_counter_ns()

        def on_llm_end(self, response, *, run_id, **kwargs):
            self.calls_ns.append(time.perf_counter_ns() - self._started.pop(run_id))

    def build_tool(name, tool_def):
        def run(**kwargs):
            ebp.simulate_latency(tool_def)
            return json.dumps(tool_def.get("fixedResponse", {"status": "success"}))

        return StructuredTool.from_function(
            func=run,
            name=name,
            description=tool_def["description"],
            args_schema=tool_def["parameters"],
        )

    agent_def = workload["agent"]
    tools = [build_tool(name, tool_def) for name, tool_def in agent_def["tools"].items()]
    # No temperature or top_p: current Gemini models refuse or ignore them.
    model = ChatGoogleGenerativeAI(model=workload["model"], google_api_key=api_key)
    agent = create_react_agent(model, tools, prompt=agent_def["instructions"])

    timer = ModelTimer()
    turn_start = time.perf_counter_ns()
    agent.invoke(
        {"messages": [{"role": "user", "content": agent_def["userMessage"]}]},
        config={"callbacks": [timer]},
    )
    turn_ns = time.perf_counter_ns() - turn_start

    ebp.print_metrics("langgraph", timer.first_call_epoch_ns, turn_ns, timer.calls_ns)


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""
External Benchmark Protocol (EBP) harness for the Google Gen AI Python SDK.

Runs the workload once with direct `generate_content` calls and a hand-written tool loop. There
is no agent framework here: the overhead it reports is this script's own loop and the tools'
simulated latency, a floor to read a framework's number against.

Usage:
    python3 bench_gemini_sdk.py <workload.json>

Requires:
    - GOOGLE_API_KEY environment variable
    - BENCH_START_EPOCH_NS environment variable (injected by adk-bench)
    - pip install google-genai
"""

import time

import ebp


def main():
    workload = ebp.load_workload("bench_gemini_sdk.py")
    api_key = ebp.require_api_key()

    from google import genai
    from google.genai import types

    agent_def = workload["agent"]
    tools = agent_def["tools"]
    client = genai.Client(api_key=api_key)
    # No temperature or top_p: current Gemini models refuse or ignore them.
    config = types.GenerateContentConfig(
        system_instruction=agent_def["instructions"],
        tools=[
            types.Tool(
                function_declarations=[
                    types.FunctionDeclaration(
                        name=name,
                        description=tool_def["description"],
                        parameters_json_schema=tool_def["parameters"],
                    )
                    for name, tool_def in tools.items()
                ]
            )
        ]
        if tools
        else None,
        automatic_function_calling=types.AutomaticFunctionCallingConfig(disable=True),
    )

    first_call_epoch_ns = 0
    model_calls_ns = []
    turn_start = time.perf_counter_ns()
    contents = [types.UserContent(agent_def["userMessage"])]
    # Twice the expected calls bounds a model that keeps asking for tools.
    for _ in range(2 * workload["expectedTurns"]):
        first_call_epoch_ns = first_call_epoch_ns or time.time_ns()
        call_start = time.perf_counter_ns()
        response = client.models.generate_content(
            model=workload["model"], contents=contents, config=config
        )
        model_calls_ns.append(time.perf_counter_ns() - call_start)

        calls = response.function_calls
        if not calls:
            break
        contents.append(response.candidates[0].content)
        results = []
        for call in calls:
            tool_def = tools.get(call.name, {})
            ebp.simulate_latency(tool_def)
            results.append(
                types.Part.from_function_response(
                    name=call.name,
                    response={"result": tool_def.get("fixedResponse", {"status": "success"})},
                )
            )
        contents.append(types.Content(role="user", parts=results))
    turn_ns = time.perf_counter_ns() - turn_start

    ebp.print_metrics("gemini-python-sdk", first_call_epoch_ns, turn_ns, model_calls_ns)


if __name__ == "__main__":
    main()

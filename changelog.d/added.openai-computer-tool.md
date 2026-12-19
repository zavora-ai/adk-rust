- **OpenAI's computer tool on the governed path** (`adk-computer-use`, feature `openai-computer`):
  `OpenAIComputerTool` declares OpenAI's GA `computer` tool and runs each `computer_call` over a
  `ComputerActuator`. Pending safety checks go to a person first and are acknowledged only on an
  approval; each action is authorized on its own, in order, under the matching computer use
  member name (`computer.left_click`, `computer.type`, ...); the authorized actions run with
  `perform_batch`, and the first refused, held or failed action stops the rest. Clicks go to the
  accessibility element an `ElementResolver` finds at their pixel where the actuator clicks
  elements. The call is always answered with a screenshot.

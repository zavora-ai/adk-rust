- **OpenAI's computer tool on the governed path** (`adk-computer-use`, feature `openai-computer`):
  `OpenAIComputerTool` is a toolset for OpenAI's GA `computer` tool over a `ComputerActuator`:
  the `computer` tool, one member tool per kind of action (`computer.left_click`,
  `computer.type`, ...) and `computer.capture_screen`. The OpenAI Responses client expands each
  `computer_call` into one call per action (`x-adk-openai-computer-member`), so the agent
  governs each action on its own path — policy, held calls, the kill switch, budgets, lanes and
  the action ledger — in one ordered batch that stops at the first refused, held or failed
  action, and folds the answers into one `computer_call_output` with the latest screenshot.
  Pending safety checks are acknowledged only on a decision from the run's confirmation handler
  or approval store. Clicks go to the accessibility element an `ElementResolver` finds at their
  pixel where the actuator clicks elements.

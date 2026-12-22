- **Wrapped agents answer for the agent inside them** (`adk-harness`, `adk-graph`, `adk-vision`):
  a harness and its governed root screen the user's message with their root agent's input
  guardrails before it is saved, and follow its transfer policy. A `GraphAgent` screens the
  message with the agents its nodes run, subgraphs included, and prewarms and closes them;
  `Node::agent` names the agent a node runs.

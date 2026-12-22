- **Wrapped agents answer for the agent inside them** (`adk-harness`, `adk-graph`, `adk-vision`):
  a harness and its governed root screen the user's message with their root agent's input
  guardrails before it is saved, and follow its transfer policy. A `GraphAgent` screens the
  message with the agents of the nodes certain to receive it, and prewarms and closes the agents
  of all its nodes, subgraphs included. `Node::agent` names the agent a node runs, and
  `Node::input_agents` those that read the graph's own input.

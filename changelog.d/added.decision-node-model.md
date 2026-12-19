- **`DecisionNode` and `DecisionAgent` on any decision model** (`adk-graph`, `adk-agent`):
  `DecisionNode::decision_model` and `DecisionAgentBuilder::decision_model` take an
  `Arc<dyn DecisionModel>`. The route is the answer's most probable option, held to
  `min_confidence` by the answer's confidence, and the decision record gains `readout` and
  `confidence_kind` beside the choice. The prompted decision stays the default and keeps its
  record unchanged.

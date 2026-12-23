- **A changed graph no longer skips a waiting node** (`adk-graph`): resuming a thread whose
  pending node or waiting join was renamed or removed fails with
  `GraphError::PendingNodesNotFound` (`graph.node_not_found`) in every execution mode. It
  reported success without running the node. Nothing is stored, so a graph with the node still
  resumes the thread. A waiting join that the changed graph reaches by one edge runs once
  instead of twice.

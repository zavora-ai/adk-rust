- **Tool wrappers forward call intent and resource lanes** (`adk-auth`, `adk-harness`,
  `adk-kernel`, `adk-vision`, `adk-website`, `adk-graph`): the RBAC and scope wrappers, the
  harness's tool wrappers, `CrossingTool`, `LocalOnlyTool` and the nurture send forward
  `Tool::call_intent` and `Tool::resource_lane`, so a hidden argument of a wrapped `IntentTool`
  is returned unmade and a wrapped desktop tool takes its lane. `GovernedBrowserTool` also
  forwards its batch group and approval evidence. `SandboxTool`, `BashTool` and
  `VertexSandboxTool` report `EffectClass::Execute`. A graph node's agent takes its caller's
  resource lanes.

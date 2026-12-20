- **Effect classes in core** (`adk-core`, `adk-tool`): `adk_core::EffectClass` names what a
  tool does to the world, ordered by gravity, and adds `execute` and `system_change` to the
  kernel's eight classes. `Tool::effect_class()` defaults to `read` for a read-only tool and
  `other` for every other; MCP tools map `destructiveHint: true` to `delete`, the
  code-execution tools (`adk-tool`'s `code` presets and `adk-code`'s `CodeTool`) report
  `execute`, driver and screen-action tools report their manifest's class, and every tool
  wrapper forwards its inner tool's class. `PolicyCall` gains `effect_class` and
  `declared_effect`; `effective_effect()` takes the graver of the two, so a model's declared
  effect only raises a call's class, and `has_effect(class)` matches a category on either. A
  call with a declared class is put to the policy and the decision gate with and without it, and
  the stricter answer stands, so a declaration never moves a call out of a held category.

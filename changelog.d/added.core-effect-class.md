- **Effect classes in core** (`adk-core`, `adk-tool`): `adk_core::EffectClass` names what a
  tool does to the world, ordered by gravity, and adds `execute` and `system_change` to the
  kernel's eight classes. `Tool::effect_class()` defaults to `read` for a read-only tool and
  `other` for every other; MCP tools map `destructiveHint: true` to `delete`, and wrapper
  toolsets forward their inner tool's class. `PolicyCall` gains `effect_class` and
  `declared_effect`; `effective_effect()` takes the graver of the two, so a model's declared
  effect only raises a call's class.

- **DeepSeek effort on its own scale** (`adk-model`): `DeepSeekEffort` (`None`, `Low`,
  `High`, `Max`) and `DeepSeekClient::with_effort` set every call's reasoning effort, with
  `None` turning thinking off. `DeepSeekClient` reads a request's
  `adk_core::RequestOptions::effort` over `GenerateContentConfig::effort`, sends `minimal`,
  `medium` and `xhigh` as the API aliases them, and refuses them before sending with
  `model.deepseek.effort_unsupported` under `EffortPolicy::Refuse`.

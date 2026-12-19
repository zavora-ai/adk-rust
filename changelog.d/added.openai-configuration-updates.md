- **`OpenAIResponsesClient` sends configuration changes and compaction policies**
  (`adk-model`): a `ConfigChange` in a model turn becomes a `configuration_update` item in its
  place (effort, output format, tools added, removed or replaced), and is left out for a model
  without updates or a truncating request. `RequestOptions::compaction` sends
  `context_management` (`Auto`) or a trailing `compaction_trigger` (`OnDemand`), and a model
  without compaction refuses it. `compact_history` leaves out configuration updates and the
  trigger, which the endpoint refuses, and forwards `safety_identifier`.

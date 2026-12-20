- **Standing grants and pause per task** (`adk-core`, `adk-runner`): a run names its task with
  `RunConfigBuilder::task` (`RunConfig::task`, `TASK_METADATA_KEY`). A `StandingGrant` approves
  one effect class within one task until it lapses: `record_standing_grant` audits and stores it,
  `ApprovalStore::grant_standing` and `standing_grant_for` keep it (`InMemoryApprovalStore`
  implements both; the defaults hold none), and the governed path answers a held call of exactly
  that class in that task — never a `financial` or `publish_public` call, one a person asked for,
  one the decision gate holds, or one whose class is unknown. `GovernanceControl::pause_task` and
  `resume_task` hold a task's runs at their next tool call while other tasks proceed; a freeze
  still ends them. `GovernanceScope::Task` keys a task's state, and a mirrored control reads a
  frozen task state as a pause. Spec 3.8 §7.11.

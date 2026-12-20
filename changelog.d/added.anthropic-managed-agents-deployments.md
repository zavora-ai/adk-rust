- **Managed Agents completeness** (`adk-anthropic`, `managed-agents`): `update_agent`,
  `list_agent_versions`, `update_session`, `list_environments` and `update_environment`;
  deployments (`create_deployment`, `update_deployment`, `get_deployment`, `list_deployments`,
  `pause_deployment`, `unpause_deployment`, `archive_deployment`, `run_deployment`) and their
  runs (`list_deployment_runs`, `get_deployment_run`); the self-hosted work queue
  (`poll_work`, `ack_work`, `heartbeat_work`, `get_work`) with
  `ManagedAgentsClient::from_bearer_token` for the environment key.
  These paths and fields are unverified against the live API; a `WorkItem`'s `secret` is never
  serialized and its `Debug` output redacts credential-like fields.

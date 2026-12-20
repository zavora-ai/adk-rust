- **Anthropic retries** (`adk-anthropic`): multipart uploads — `Anthropic::upload_file`,
  `upload_file_with_expiry`, `create_skill_files` and `create_skill_version` — are sent once
  and never retried, since a retry can store a second file or Skill; `upload_file` retried in
  3.0. An error response's `x-should-retry: true` retries any status but a 4xx, which the
  status still decides; `x-should-retry: false` stops any retry.

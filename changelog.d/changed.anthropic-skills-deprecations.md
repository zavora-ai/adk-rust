- **Beta Skills methods deprecated** (`adk-anthropic`): `Anthropic::create_skill`,
  `get_skill`, `update_skill` and `list_skills` send the beta Skills shapes the API no longer
  takes; use `create_skill_files`, `retrieve_skill`, `create_skill_version` and
  `list_skills_page`. They are unchanged otherwise.

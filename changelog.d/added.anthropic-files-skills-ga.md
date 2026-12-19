- **Anthropic Files and Skills GA** (`adk-anthropic`): `list_files_page` (`FilePage`, by page
  token or up to 100 IDs), `get_file_metadata` and `upload_file_with_expiry`
  (`expires_in_seconds`) return the GA `FileMetadata` with `expires_at`; `create_skill_files`
  uploads a Skill as multipart `files[]`, and `create_skill_version`, `retrieve_skill`,
  `list_skills_page`, `list_skill_versions`, `retrieve_skill_version` and
  `delete_skill_version` return the GA `Skill` and `SkillVersion`.

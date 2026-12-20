- **`Anthropic::list_files` deprecated** (`adk-anthropic`): the generally available Files API
  answers with `next_page` and no `has_more`, so `list_files` reads only the first page; use
  `list_files_page`. `FilesClient` stays on the `files-api-2025-04-14` beta in 3.x.

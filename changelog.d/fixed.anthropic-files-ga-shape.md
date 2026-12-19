- **Anthropic file lists** (`adk-anthropic`): `PaginatedList::has_more` defaults to `false`
  and `FileObject` reads the GA shape (`size_bytes`, RFC 3339 `created_at`, no `purpose`), so
  `Anthropic::list_files` and `get_file` parse the generally available responses.

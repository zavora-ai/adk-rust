- **`read_file`, `grep` and `glob` results stay within a byte bound** (`adk-devtools`): a
  result takes at most `INLINE_RESULT_BYTES` (120,000) bytes as JSON, or
  `Workspace::max_output_bytes` when that is smaller, so a search over long lines no longer
  produces a request the provider refuses. A cut result keeps whole matches, paths or lines,
  clips a `grep` line to 2,000 bytes and a `read_file` line too long to fit on its own, and adds
  `truncated: true`, a `hint` naming how to continue and, for `grep` and `glob`,
  `total_matches`. Results within the bound are unchanged.

- **`cargo adk bench --external-config` sends the workload it measured** (`cargo-adk`): with
  `--workload <file>`, external frameworks received the path of a file that did not exist. They
  receive the file's workload with the measured model, and are skipped with a warning when no
  workload can be sent.

- **Untrusted content cannot close its block with `</UNTRUSTED-CONTENT>`** (`adk-core`,
  `adk-harness`, `adk-cli`): only the lowercase closing tag was escaped, in `untrusted_block` and
  in the hook-note, memory, memory-facts and project-instructions blocks. Every case and spacing is
  now escaped, by the new `adk_core::escape_closing_tag`.

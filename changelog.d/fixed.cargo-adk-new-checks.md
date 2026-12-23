- **`cargo adk new` refuses a name cargo would refuse** (`cargo-adk`): a name that is not a valid
  package name, such as `1agent` or `fn`, fails before any file is written, and an unknown
  `--provider` is reported as one, with the supported providers.

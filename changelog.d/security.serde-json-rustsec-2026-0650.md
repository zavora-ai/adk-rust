- **`serde_json` 1.0.157 is the workspace minimum** — earlier versions carry
  RUSTSEC-2026-0650, a denial of service when parsing untrusted JSON. The workspace,
  `adk-plugin` and `awp-types` require `1.0.157`, and every lockfile resolves to it.
  Rebuild a deployed server whose lockfile resolves `serde_json` below 1.0.157.

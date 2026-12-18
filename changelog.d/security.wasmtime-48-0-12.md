- **`adk-sandbox` requires Wasmtime 48.0.12** (`wasm` feature): earlier 48.x releases
  carry RUSTSEC-2026-0633 to RUSTSEC-2026-0643 and RUSTSEC-2026-0646 to
  RUSTSEC-2026-0648, among them guest-triggered host segfaults and memory corruption,
  missing Spectre guards on bulk memory operations, and fuel limits a guest can exceed.
  48.0.12 also fixes three advisories published on 2026-12-17. Rebuild a deployment
  whose lockfile resolves `wasmtime` below 48.0.12.

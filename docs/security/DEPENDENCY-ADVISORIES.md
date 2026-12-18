# Dependency Security Advisories

## Overview

This document tracks known security advisories affecting ADK-Rust transitive dependencies. Each entry includes the advisory identifier, affected crate, severity assessment, impact on ADK-Rust, current status, and disposition (accepted risk, mitigation planned, or resolved).

The purpose of this file is to provide transparency to consumers about the security posture of ADK-Rust's dependency tree and to document informed risk-acceptance decisions where upstream fixes are unavailable or upgrades are deferred.

These accepted advisories are also configured in [`.cargo/audit.toml`](../../.cargo/audit.toml) so that `cargo audit` passes in CI while still surfacing new, unreviewed advisories.

**Last reviewed:** 2026-12-18 (3.1.0)

---

## Resolved in 2.0.0

| Advisory | Crate | Resolution |
|---|---|---|
| RUSTSEC-2026-0193, RUSTSEC-2026-0213 | `ammonia` | Lockfile updated to 4.1.4. |
| RUSTSEC-2026-0204 | `crossbeam-epoch` | Lockfile updated to 0.9.20. |
| RUSTSEC-2026-0194, RUSTSEC-2026-0195 | `quick-xml` (declared) | `adk-eval` now requires quick-xml 0.41. The transitive 0.26 copy is covered below. |
| RUSTSEC-2026-0222, RUSTSEC-2026-0223 | `wasmtime` | Lockfile updated from 46.0.1 to 46.0.2. |

## Resolved in 2.1.0

| Advisory | Crate | Resolution |
|---|---|---|
| RUSTSEC-2026-0176, RUSTSEC-2026-0177 | `pyo3` | Monty updated to 0.0.21, which selects jiter 0.16 and PyO3 0.29.2. The old advisory exceptions were removed from both audit policies. |
| RUSTSEC-2026-0258 | `h2` | Updated the HTTP/2 1.x stack to h2 0.4.19, moved Azure Identity to its matching 0.22 SDK generation, and disabled the AWS Secrets Manager legacy Hyper 0.14 TLS feature. The vulnerable h2 0.3 line is no longer in the lockfile. |

## Resolved since 2.1.0

| Advisory | Crate | Resolution |
|---|---|---|
| RUSTSEC-2026-0098, RUSTSEC-2026-0099, RUSTSEC-2026-0104 | `rustls-webpki` | The lockfile no longer contains a `rustls-webpki` release below 0.103.12. Neither `cargo audit` nor `cargo deny` reports the advisories, and the exceptions were removed from both policies. |

## Resolved in 2.3.0

| Advisory | Crate | Resolution |
|---|---|---|
| RUSTSEC-2026-0321, RUSTSEC-2026-0322, RUSTSEC-2026-0323, RUSTSEC-2026-0324, RUSTSEC-2026-0325, RUSTSEC-2026-0326, RUSTSEC-2026-0327 | `wasmtime`, `wasmtime-wasi` | Lockfile updated from 48.0.3 to 48.0.5 (#704). |
| RUSTSEC-2026-0285 | `rustls` | Workspace and example lockfiles updated to 0.23.45 (#687). |

## Resolved since 2.3.0

| Advisory | Crate | Resolution |
|---|---|---|
| RUSTSEC-2021-0157, RUSTSEC-2021-0158 | `ammonia` | Lockfile updated from 4.1.4 to 4.1.8. |
| RUSTSEC-2026-0338, RUSTSEC-2026-0340, RUSTSEC-2026-0343 | `quinn-proto` | Workspace and example lockfiles updated to 0.11.19. |
| RUSTSEC-2026-0346, RUSTSEC-2026-0347, RUSTSEC-2026-0348, RUSTSEC-2026-0349 | `rustls` | Workspace and example lockfiles updated from 0.23.45 to 0.23.46. |
| RUSTSEC-2026-0352 through RUSTSEC-2026-0359, RUSTSEC-2026-0361 through RUSTSEC-2026-0364 | `wasmtime`, `wasmtime-wasi` | Lockfile updated from 48.0.5 to 48.0.6, with the matching Cranelift 0.135.6 crates. Wasmtime 49.0.3 requires Rust 1.96. |
| RUSTSEC-2026-0367, RUSTSEC-2026-0368, RUSTSEC-2026-0369 | `zip` (declared) | The workspace `zip` dependency (`adk-skill`, `adk-cli` tests) now requires zip 9. The transitive zip 0.6, 6, and 7 copies are covered below. |
| RUSTSEC-2026-0378, RUSTSEC-2026-0379 | `wasmtime`, `wasmtime-wasi` | Lockfile updated from 48.0.6 to 48.0.7, with the matching Cranelift 0.135.7 crates. Wasmtime 49 requires Rust 1.96. |
| RUSTSEC-2026-0381, RUSTSEC-2026-0383 | `webpki-roots`, `webpki-root-certs` | Workspace and example lockfiles updated to 1.0.10. |
| RUSTSEC-2026-0382 | `rustls-webpki` | Workspace and example lockfiles updated to 0.103.16. |
| RUSTSEC-2026-0453, RUSTSEC-2026-0454 | `surrealdb`, `surrealdb-core` | `adk-rag`'s SurrealDB backend is removed, and `surrealdb`, `affinitypool`, and `reblessive` with it. |
| RUSTSEC-2026-0235 | `rkyv` 0.7 | Left the lockfile with `rust_decimal`, a SurrealDB dependency. The remaining rkyv is 0.8.18, on the patched line. |
| RUSTSEC-2023-0071 | `rsa` | Left the lockfile with the SurrealDB backend; no other dependency resolves `rsa`. |

## Resolved in 3.0.0

| Advisory | Crate | Resolution |
|---|---|---|
| RUSTSEC-2026-0457, RUSTSEC-2026-0461, RUSTSEC-2026-0462 | `rmcp` | Lockfile updated from 3.5.1 to 3.10.0; every manifest now requires rmcp 3.9. |
| RUSTSEC-2026-0420, RUSTSEC-2026-0422, RUSTSEC-2026-0423, RUSTSEC-2026-0424 | `wasmtime`, `wasmtime-wasi` | Lockfile updated from 48.0.7 to 48.0.8; `adk-sandbox` now requires 48.0.8. |
| RUSTSEC-2026-0566 to RUSTSEC-2026-0573, RUSTSEC-2026-0587 | `wasmtime`, `wasmtime-wasi` | Lockfile updated from 48.0.8 to 48.0.10; `adk-sandbox` now requires 48.0.10. |
| RUSTSEC-2026-0592 | `url` | Workspace and example lockfiles updated from 2.5.8 to 2.5.9. |
| RUSTSEC-2026-0594 | `cookie` | Workspace and example lockfiles updated from 0.18.2 to 0.18.3. |
| RUSTSEC-2026-0414, RUSTSEC-2026-0433 | `pulldown-cmark` | Lockfile updated from 0.13.4 to 0.13.6; `adk-site` and `adk-surface` now require 0.13.6. |
| RUSTSEC-2026-0391, RUSTSEC-2026-0398, RUSTSEC-2026-0403, RUSTSEC-2026-0410 | `zstd`, `zstd-safe`, `zstd-sys` | Lockfile updated to zstd 0.13.5, zstd-safe 7.4.1, and zstd-sys 2.1.3. |
| RUSTSEC-2026-0538 | `quinn-udp` | Lockfile updated from 0.5.15 to 0.5.16. |
| RUSTSEC-2026-0367, RUSTSEC-2026-0368, RUSTSEC-2026-0369, RUSTSEC-2026-0429, RUSTSEC-2026-0545, RUSTSEC-2026-0547, RUSTSEC-2026-0548 (zip 6.0.0) | `zip` | `adk-audio` requires `ndarray-npy` 0.11, which is on zip 9; zip 6.0.0 left the lockfile. |
| RUSTSEC-2026-0386 | `tokio` (unsound) | Lockfile updated to 1.54.1; the workspace now requires tokio 1.53.3. |
| RUSTSEC-2026-0486, RUSTSEC-2026-0442 | `rustix`, `arrow-data` (unsound) | Lockfile updated to patched releases. |

## Resolved in 3.1.0

| Advisory | Crate | Resolution |
|---|---|---|
| RUSTSEC-2026-0649, RUSTSEC-2026-0650, RUSTSEC-2026-0659 | `serde_json` | The workspace, `adk-plugin` and `awp-types` require 1.0.157; every lockfile resolves to it. |
| RUSTSEC-2026-0633 to RUSTSEC-2026-0643, RUSTSEC-2026-0646 to RUSTSEC-2026-0648 | `wasmtime`, `wasmtime-wasi` | Lockfile updated from 48.0.10 to 48.0.12, with the matching Cranelift 0.135.12 crates; `adk-sandbox` now requires 48.0.12. 48.0.12 also fixes GHSA-pjcp-54pf-p75p, GHSA-gcf4-4grr-pjg8 and GHSA-2fwf-9c8x-wc25, published 2026-12-17. Wasmtime 51 requires Rust 1.97. |

---

## Active Advisories

---

### RUSTSEC-2026-0194, RUSTSEC-2026-0195 — quick-xml 0.26: parser denial of service

- **Crate:** `quick-xml` (0.26.0)
- **Severity:** High (7.5) — availability only
- **Advisories:**
  - [RUSTSEC-2026-0194](https://rustsec.org/advisories/RUSTSEC-2026-0194) — quadratic run time checking a start tag for duplicate attribute names
  - [RUSTSEC-2026-0195](https://rustsec.org/advisories/RUSTSEC-2026-0195) — unbounded namespace-declaration allocation in `NsReader`
- **ADK Impact:** `adk-rag` → `lancedb` → `lance-testing` → `pprof` → `inferno` → `quick-xml 0.26`, behind the optional `adk-rag/lancedb` feature.
- **Status:** Patched upstream in quick-xml ≥ 0.41. The 0.26 copy cannot be updated from this workspace: `lancedb` declares `lance-testing` as a normal (not dev) dependency with `default = []`, so no feature selection removes the path. It needs a `lancedb` release that moves `lance-testing` to dev-dependencies.
- **Disposition:** Accepted risk — no ADK-reachable path
- **Conditions:** Both advisories require the attacker to control XML fed to the parser.
- **ADK-Specific Context:** `inferno` parses only the flamegraph SVG that `pprof` generates in-process during profiling. No ADK-Rust request, document, or tool input reaches this parser, and the profiler is not invoked by the RAG backend at runtime.
- **Mitigation:** The crates this workspace declares directly are on the patched line — `adk-eval` requires quick-xml 0.41. `deny.toml` bans `quick-xml < 0.41` with `inferno` as the sole permitted wrapper, so a direct regression cannot hide behind this exception.

---

### RUSTSEC-2026-0367, RUSTSEC-2026-0368, RUSTSEC-2026-0369, RUSTSEC-2026-0429, RUSTSEC-2026-0545, RUSTSEC-2026-0546, RUSTSEC-2026-0547, RUSTSEC-2026-0548 — zip < 9

- **Crate:** `zip` (0.6.6, 7.4.0)
- **Severity:** High (7.3) for RUSTSEC-2026-0367, Critical (9.1) for RUSTSEC-2026-0369, High (7.5, availability) for RUSTSEC-2026-0429 and RUSTSEC-2026-0547, High (7.4) for RUSTSEC-2026-0546, Medium (6.5, integrity) for RUSTSEC-2026-0545; RUSTSEC-2026-0368 and RUSTSEC-2026-0548 are unscored
- **Advisories:**
  - [RUSTSEC-2026-0367](https://rustsec.org/advisories/RUSTSEC-2026-0367) — SUID, SGID, and sticky bits preserved from archive attributes during extraction
  - [RUSTSEC-2026-0368](https://rustsec.org/advisories/RUSTSEC-2026-0368) — symbolic links created with attacker-chosen targets outside the destination
  - [RUSTSEC-2026-0369](https://rustsec.org/advisories/RUSTSEC-2026-0369) — Unix permissions applied through extracted symlinks outside the destination
  - [RUSTSEC-2026-0429](https://rustsec.org/advisories/RUSTSEC-2026-0429) — process abort on a symlink entry with a huge declared size
  - [RUSTSEC-2026-0545](https://rustsec.org/advisories/RUSTSEC-2026-0545) — WinZip AES entries returned without checking their authentication code when the data ends early or is empty
  - [RUSTSEC-2026-0546](https://rustsec.org/advisories/RUSTSEC-2026-0546) — `ZipArchive::extract` writes outside the destination through absolute or chained symlink targets (zip 7.2 to 8)
  - [RUSTSEC-2026-0547](https://rustsec.org/advisories/RUSTSEC-2026-0547) — legacy Shrink, Reduce and Implode decoders preallocate the declared uncompressed size (zip 5.1 to 8)
  - [RUSTSEC-2026-0548](https://rustsec.org/advisories/RUSTSEC-2026-0548) — `ZipStreamReader` extracts entries under local-header names that can differ from the central directory
- **ADK Impact:**

  | zip | Dependency path | Feature | Vulnerable code reached |
  |---|---|---|---|
  | 7.4.0 | `adk-audio` → `candle-core` 0.9.2, also via `qwen_tts` 0.1.1 | `adk-audio/qwen3-tts` | No — reads `.npz`/`.pth` entries by name with `ZipArchive`, writes `.npz` |
  | 7.4.0 | `adk-mistralrs` → `mistralrs` 0.8.1 → `candle-core` 0.10.2 | default | No — same `candle-core` code |
  | 0.6.6 | `adk-realtime` → `webrtc-sys-build` 0.3.18 | `adk-realtime/livekit` | Build time only — `ZipArchive::extract` on LiveKit's libwebrtc release archive |

- **Status:** Patched upstream in zip ≥ 9.0.0 (≥ 9.0.5 for RUSTSEC-2026-0548). No release of either wrapper path depends on zip 9: `qwen_tts` 0.1.1 requires `candle-core` 0.9, and `mistralrs` 0.8.1 requires `candle-core` 0.10.2 (`candle-core` 0.11.1 is on zip 9, but nothing that ADK depends on uses it). `webrtc-sys-build` 0.3.20 and later are on zip 9 but download a libwebrtc whose headers `webrtc-sys` 0.3.40 does not compile against, so it stays pinned at 0.3.18 with the livekit 0.8.1 stack.
- **Disposition:** Accepted risk — no runtime path
- **Conditions:** RUSTSEC-2026-0367, -0368, -0369, -0429 and -0546 are in `ZipArchive::extract` and `ZipStreamReader::extract`; RUSTSEC-2026-0548 is in `ZipStreamReader` only. RUSTSEC-2026-0545 needs the `aes-crypto` feature and a password read, and RUSTSEC-2026-0547 the `legacy-zip` feature. Each requires the attacker to control the archive being read.
- **ADK-Specific Context:** The resolved graph enables no zip feature on 7.4.0 and only `deflate` on 0.6.6, so neither the AES nor the legacy decoders are compiled. `candle-core` opens archives with `ZipArchive::new` and reads single entries with `by_name`; it never extracts or streams. `webrtc-sys-build` extracts one archive at build time — LiveKit's own libwebrtc release, fetched over HTTPS from the URL the pinned release names — and a party able to substitute it already controls the native code linked into the binary. No ADK-Rust code path extracts or streams a zip archive with these versions at run time.
- **Mitigation:** The crates this workspace declares directly require zip 9.0.5, and `adk-skill` validates registry archives in memory without either extraction API. `deny.toml` bans `zip < 9` with `candle-core` and `webrtc-sys-build` as the sole permitted wrappers, so a direct regression cannot hide behind this exception. Remove the exception when `qwen_tts` and `mistralrs` move to zip 9 and `webrtc-sys-build`'s pin goes with the livekit 0.8.4 stack.

---

### RUSTSEC-2026-0459 — libsqlite3-sys 0.37: uninitialised memory from a crafted WAL file

- **Crate:** `libsqlite3-sys` (0.37.0, bundling SQLite 3.53)
- **Severity:** Medium (6.8) — local, confidentiality
- **Advisory:** [RUSTSEC-2026-0459](https://rustsec.org/advisories/RUSTSEC-2026-0459) (CVE-2026-119375)
- **ADK Impact:** `sqlx` → `sqlx-sqlite` 0.9.0 → `libsqlite3-sys` (`bundled`), wherever a crate enables SQLite: `adk-session/sqlite`, `adk-kernel` (default `sqlite`), `adk-website`, `adk-cli`, and the `full` tier. `adk-telemetry/sqlite` reaches the same copy through `rusqlite` 0.39.
- **Status:** Patched upstream in libsqlite3-sys ≥ 0.39 (SQLite 3.54). `sqlx-sqlite` 0.9.0, the latest release, requires `libsqlite3-sys < 0.38`, and `links = "sqlite3"` allows only one copy in a build, so neither `sqlx` nor `rusqlite` can move until `sqlx` does.
- **Disposition:** Upgrade deferred — no fixed release can be selected
- **Conditions:** The process must open a database file together with a `-wal` file that a less trusted party wrote, with a page size different from the database's.
- **ADK-Specific Context:** ADK-Rust opens SQLite databases it creates itself, at paths the operator configures (session, kernel, website, and span stores). An attacker who can already write those files can also change their contents directly.
- **Mitigation:** Keep SQLite database directories writable only by the service account. Remove the exception when a `sqlx` release accepts libsqlite3-sys ≥ 0.39, and raise `adk-telemetry`'s `rusqlite` to 0.41 in the same change.

---

### RUSTSEC-2026-0387 — crypto-bigint 0.5.5: timing variability

- **Crate:** `crypto-bigint` (0.5.5)
- **Severity:** Unscored — cryptographic side channel
- **Advisory:** [RUSTSEC-2026-0387](https://rustsec.org/advisories/RUSTSEC-2026-0387)
- **ADK Impact:** `adk-surface` → `p256` 0.13 → `elliptic-curve` 0.13 → `crypto-bigint` 0.5.5, and `adk-surface` → `web-push-native` 0.5.0 → `p256` 0.13, behind the opt-in `adk-surface/mobile` feature. No tier enables it.
- **Status:** Patched upstream in crypto-bigint ≥ 0.7.6, reached through `p256` 0.14. `web-push-native` 0.5.0, the latest release, requires `p256` 0.13.
- **Disposition:** Upgrade deferred — no fixed release of the wrapper
- **Conditions:** An attacker must measure the timing of many signing or key-agreement operations on the host.
- **ADK-Specific Context:** `mobile` signs VAPID tokens for web push (`adk-surface/src/mobile/vapid.rs`) and encrypts push payloads with an ephemeral ECDH key per message. A token is signed when a push notification goes out and reused for an hour per push service, so a remote party cannot request signatures on demand.
- **Mitigation:** Remove the exception when `web-push-native` releases on `p256` 0.14, and move `adk-surface` to `p256` 0.14 in the same change.

---

### RUSTSEC-2026-0450 — ocipkg 0.2.9: path traversal unpacking an OCI archive

- **Crate:** `ocipkg` (0.2.9)
- **Severity:** High (7.1) — local, integrity and availability
- **Advisory:** [RUSTSEC-2026-0450](https://rustsec.org/advisories/RUSTSEC-2026-0450)
- **ADK Impact:** `adk-mistralrs` → `mistralrs` → `candle-core` → `intel-mkl-src` 0.8.1 → `ocipkg`, behind the opt-in `adk-mistralrs/mkl` feature, at build time only.
- **Status:** Patched upstream in ocipkg ≥ 0.4.1. `intel-mkl-src` 0.8.1, the latest release, requires ocipkg 0.2.
- **Disposition:** Accepted risk — build time only
- **Conditions:** The archive being unpacked must carry an attacker-chosen image name.
- **ADK-Specific Context:** The `intel-mkl-src` build script downloads a fixed image (`ghcr.io/rust-math/rust-mkl/...:2020.1-3038006115`) that supplies the MKL library linked into the binary, so a party able to substitute it already controls linked code. No ADK-Rust runtime path uses `ocipkg`.
- **Mitigation:** Remove the exception when `intel-mkl-src` releases on ocipkg ≥ 0.4.1.

---

### RUSTSEC-2026-0543, RUSTSEC-2026-0555 — chrono and chrono-tz: unmaintained

- **Crate:** `chrono` (0.4.45), `chrono-tz` (0.8.6, 0.10.4); `chrono-tz-build` (RUSTSEC-2026-0559) and `humantime` (RUSTSEC-2026-0542) are flagged by the same announcement as transitive dependencies
- **Severity:** Informational (unmaintained notice; no vulnerability)
- **Advisories:** [RUSTSEC-2026-0543](https://rustsec.org/advisories/RUSTSEC-2026-0543), [RUSTSEC-2026-0555](https://rustsec.org/advisories/RUSTSEC-2026-0555) ([chronotope/chrono#1768](https://github.com/chronotope/chrono/issues/1768))
- **ADK Impact:** `chrono` is a direct dependency of most workspace crates, and `DateTime<Utc>` appears in their public types (sessions, events, ledgers, schedules). `chrono-tz` is declared by `adk-core` (optional), `adk-kernel` and `adk-website` for time-zone-aware schedules.
- **Status:** No release addresses the notice; the advisory recommends `jiff` or `time`.
- **Disposition:** Accepted risk — no security impact
- **Conditions:** N/A — the notice names no vulnerability.
- **ADK-Specific Context:** Replacing `chrono` changes the public API of most crates, so it is a breaking change in its own right rather than a dependency update.
- **Mitigation:** Listed in `deny.toml` and, since 3.1.0, in `.cargo/audit.toml`, where `chrono-tz-build` (reached only through `neo4rs` 0.8's `chrono-tz` 0.8) and `humantime` (reached only through `lance` and `object_store`, behind `adk-rag/lancedb`) are listed too. Remove the exceptions when the workspace moves off `chrono`.

---

### RUSTSEC-2026-0174 — http-types: ASCII invariant in `Authorization` values

- **Crate:** `http-types` (2.12.0)
- **Severity:** Informational (unsoundness notice)
- **Advisory:** [RUSTSEC-2026-0174](https://rustsec.org/advisories/RUSTSEC-2026-0174)
- **ADK Impact:** Transitive dependency via `adk-auth` → `azure_core` → `http-types`.
- **Status:** The crate is unmaintained upstream; the Azure SDK is migrating away from it.
- **Disposition:** Accepted risk — no ADK-reachable path
- **ADK-Specific Context:** ADK-Rust never constructs `http-types` header values. The Azure SDK builds its own `Authorization` headers from tokens it obtains itself.
- **Mitigation:** Listed in `deny.toml` and, since 3.1.0, in `.cargo/audit.toml`. Remove the exception when the Azure SDK drops `http-types`.

---

### RUSTSEC-2026-0574 to RUSTSEC-2026-0582 — heapless 0.7.17: unsoundness

- **Crate:** `heapless` (0.7.17)
- **Severity:** Informational (unsoundness notices)
- **Advisories:** [RUSTSEC-2026-0574](https://rustsec.org/advisories/RUSTSEC-2026-0574) through [RUSTSEC-2026-0582](https://rustsec.org/advisories/RUSTSEC-2026-0582) — `SortedLinkedList`, `Deque`, `IndexMap`, `HistoryBuf`, `spsc`, the pools, and `vec::IntoIter`'s `Drop`
- **ADK Impact:** `postcard` 1.x → `heapless` 0.7, through `postcard`'s default `heapless-cas` feature. `postcard` is reached from `wasmtime` and Cranelift (`adk-sandbox/wasm`) and from `monty` (`adk-code/embedded-python`).
- **Status:** Patched upstream in heapless ≥ 0.9.4. `postcard` 1.2.0, the latest stable release, keeps heapless 0.7 behind its default feature.
- **Disposition:** Accepted risk — no ADK-reachable path
- **Conditions:** Each notice requires calling the named `heapless` collection API.
- **ADK-Specific Context:** `postcard` uses only `heapless::Vec`, as an optional serializer output. `wasmtime`, Cranelift and `monty` serialize into `Vec<u8>` and never call the affected collections.
- **Mitigation:** Listed in `.cargo/audit.toml`; `cargo deny` does not report transitive unsoundness. Remove the exceptions when `postcard`'s default feature leaves heapless 0.7.

---

### lru 0.12.5 — Unsoundness

- **Crate:** `lru` (0.12.5)
- **Severity:** Low (memory safety, but requires specific usage patterns)
- **ADK Impact:** Transitive dependency via `adk-rag` → `tantivy`/`lancedb` → `lru`
- **Status:** Upstream issue acknowledged. The unsoundness relates to internal unsafe code that can lead to undefined behavior under specific access patterns.
- **Disposition:** Replacement planned — tracking upstream fix
- **Conditions:** The unsoundness requires specific concurrent access patterns to the LRU cache that are unlikely in ADK-Rust's single-threaded-per-request usage of tantivy/lancedb.
- **ADK-Specific Context:** The `lru` crate is used internally by tantivy and lancedb for segment caching. ADK-Rust does not directly interact with the `lru` API, and the affected code paths require concurrent mutable access patterns that the upstream libraries do not exercise.
- **Mitigation:** Monitor tantivy/lancedb releases for an update that replaces or upgrades `lru`. Consider switching to an alternative RAG backend if a fix is not forthcoming within two minor releases.

---

### RUSTSEC-2026-0097 — rand 0.7.3: `thread_rng` unsound from a custom logger

- **Crate:** `rand` (0.7.3)
- **Severity:** Informational (unsoundness notice)
- **Advisory:** [RUSTSEC-2026-0097](https://rustsec.org/advisories/RUSTSEC-2026-0097)
- **ADK Impact:** `adk-auth` → `azure_core` 0.22 → `typespec` → `http-types` → `rand` 0.7.3, behind the opt-in `adk-auth/azure-keyvault` feature.
- **Status:** Patched upstream in rand ≥ 0.8.6; the 0.7 line has no fix, and `http-types` 2.12.0, the latest release, requires rand 0.7.
- **Disposition:** Accepted risk — not compiled
- **Conditions:** rand's `log` feature, a custom logger that calls `thread_rng`, and a reseed from inside that logger.
- **ADK-Specific Context:** The resolved graph enables `std`, `alloc`, `getrandom` and `libc` on rand 0.7.3, never `log`, so the unsound path is not compiled.
- **Mitigation:** Listed in `.cargo/audit.toml`. Remove the exception when the Azure SDK drops `http-types`.

---

## Unmaintained Crates

The following crates are flagged by `cargo audit` as unmaintained. Each has been reviewed for security impact and assigned a disposition.

| Crate | Advisory | Version | Dependency Chain | Disposition | Justification |
|-------|----------|---------|-----------------|-------------|---------------|
| `async-std` | [RUSTSEC-2025-0052](https://rustsec.org/advisories/RUSTSEC-2025-0052) | 1.13.2 | `adk-auth` → `azure_security_keyvault_secrets`; `adk-realtime` → `livekit` → `async-tungstenite` | Acceptable — no security impact | Discontinued runtime, used only as transitive async shim. Will be removed when upstream migrates. |
| `atomic-polyfill` | [RUSTSEC-2023-0089](https://rustsec.org/advisories/RUSTSEC-2023-0089) | 1.0.3 | `adk-sandbox` → `wasmtime` → `postcard` → `heapless`; `adk-code` → `monty` → `postcard` → `heapless` | Acceptable — no security impact | Polyfill for non-std targets. ADK-Rust uses std only. |
| `audiopus_sys` | [RUSTSEC-2026-0150](https://rustsec.org/advisories/RUSTSEC-2026-0150) | 0.2.2 | `adk-realtime` → `audiopus` | Replacement planned | Tracking replacement with `opus-rs` or direct `libopus-sys`. |
| `backoff` | [RUSTSEC-2025-0012](https://rustsec.org/advisories/RUSTSEC-2025-0012) | 0.4.0 | `adk-session` → `neo4rs`/`firestore` | Acceptable — no security impact | Pure-Rust retry logic. Functional despite unmaintained status. |
| `bincode` | [RUSTSEC-2025-0141](https://rustsec.org/advisories/RUSTSEC-2025-0141) | 1.3.3 | `adk-surface` → `syntect` | Acceptable — no security impact | Reads syntect's packed syntax and theme dumps. No direct ADK usage. |
| `fxhash` | [RUSTSEC-2025-0057](https://rustsec.org/advisories/RUSTSEC-2025-0057) | 0.2.1 | `adk-mistralrs` → `mistralrs` → `bm25` | Acceptable — no security impact | Non-crypto hash for BM25 lookup tables. No security context. |
| `instant` | [RUSTSEC-2024-0384](https://rustsec.org/advisories/RUSTSEC-2024-0384) | 0.1.13 | `adk-auth` → `azure_core` → `http-types` → `futures-lite` → `fastrand` | Acceptable — no security impact | Time shim for non-WASM. Delegates to `std::time::Instant` on native. |
| `number_prefix` | [RUSTSEC-2025-0119](https://rustsec.org/advisories/RUSTSEC-2025-0119) | 0.4.0 | `adk-mistralrs` → `mistralrs` → `indicatif`; `adk-audio` → `tokenizers` → `indicatif` | Acceptable — no security impact | Number formatting for progress bars. No unsafe code. |
| `ocipkg` | [RUSTSEC-2026-0449](https://rustsec.org/advisories/RUSTSEC-2026-0449) | 0.2.9 | `adk-mistralrs` → `mistralrs` → `candle-core` → `intel-mkl-src` (`adk-mistralrs/mkl`) | Acceptable — build time only | Fetches the MKL image in `intel-mkl-src`'s build script; its path traversal (RUSTSEC-2026-0450) is covered above. Added 2026-12-18. |
| `paste` | [RUSTSEC-2024-0436](https://rustsec.org/advisories/RUSTSEC-2024-0436) | 1.0.15 | Multiple crates (adk-mistralrs, adk-audio, adk-browser, adk-eval, adk-rag, adk-code, adk-auth, adk-session) | Acceptable — no security impact | Compile-time macro. No runtime behavior. Widely used across Rust ecosystem. |
| `pin-utils` | [RUSTSEC-2026-0441](https://rustsec.org/advisories/RUSTSEC-2026-0441) | 0.1.1 | `adk-auth` → `azure_security_keyvault_secrets` 0.1 → `async-std` (`adk-auth/azure-keyvault`) | Acceptable — no security impact | Pinning macros inside `async-std`, itself listed above. Added 2026-12-18. |
| `rustls-pemfile` | [RUSTSEC-2025-0134](https://rustsec.org/advisories/RUSTSEC-2025-0134) | 1.0.4, 2.2.0 | `adk-auth` → `azure_identity`/`oauth2`/`reqwest`; `adk-rag` → `qdrant-client`; `adk-tool` → `google-cloud-spanner` | Replacement planned | Superseded by built-in `rustls` PEM parser. Will be removed as deps update. |
| `ttf-parser` | [RUSTSEC-2026-0192](https://rustsec.org/advisories/RUSTSEC-2026-0192) | 0.25.1 | `adk-vision` → `oar-ocr` → `imageproc` → `ab_glyph` → `owned_ttf_parser` (`adk-vision/ocr`) | Acceptable — no security impact | Font parsing for `imageproc`'s text drawing; ADK passes it no font data. Added 2026-12-18. |
| `unsafe-libyaml` | [RUSTSEC-2024-0449](https://rustsec.org/advisories/RUSTSEC-2024-0449) | 0.2.11 | `adk-rag` → `lancedb` → `lance-tokenizer` → `lindera` → `serde_yaml_ng` (`adk-rag/lancedb`) | Acceptable — no security impact | `lindera` reads its tokenizer config file with it. ADK's own YAML uses `serde-saphyr`. Added 2026-12-18. |
| `zbus_names`, `zvariant`, `zvariant_derive` | [RUSTSEC-2026-0371](https://rustsec.org/advisories/RUSTSEC-2026-0371), [RUSTSEC-2026-0370](https://rustsec.org/advisories/RUSTSEC-2026-0370), [RUSTSEC-2026-0372](https://rustsec.org/advisories/RUSTSEC-2026-0372) | 3.0.0, 4.2.0, 4.2.0 | `adk-cli`, `adk-harness` (`encrypted`) → `keyring` 3.6 → `zbus` 4, on Linux | Upgrade deferred | Merged into `zbus` 6. `keyring` 3.6.3 is the last 3.x release; the exceptions go with the move to `keyring` 4. Added 2026-12-18. |

---

## Disposition Legend

| Disposition | Meaning |
|---|---|
| **Accepted risk** | Vulnerability exists but exploitability conditions make it low-impact for ADK-Rust's usage patterns. No immediate action planned. |
| **Replacement planned** | A fix or replacement is expected upstream. ADK-Rust will upgrade when available. |
| **Upgrade deferred** | A fix exists but cannot be applied yet due to compatibility constraints. Scheduled for a future release. |
| **Resolved** | Advisory has been addressed. Entry retained for audit trail. |

---

## Non-OSI dependency licenses

Two optional features link code under a license that is not OSI-approved, and one
links file-level copyleft code. Each is allowed per-crate in
[`deny.toml`](../../deny.toml) rather than through the global allow-list, so enabling
the feature is a visible decision.

| Crate | License | Reached through | Note |
|---|---|---|---|
| `intel-mkl-src` | Intel Simplified Software License | `adk-mistralrs/mkl` | Intel's redistribution terms apply to the bundled MKL binaries. |
| `adk-vision-sam-codec` | SAM License (`LicenseRef-SAM`) | `adk-vision/sam-codec`, `adk-cli/vision-sam-codec` | This workspace's port of Meta's `@meta-sam/parser` mask codec, distributed under the SAM License as its clause 1.b.i requires; use restrictions apply, and `adk-vision` refuses it until a person records acceptance. |
| `inferno` | CDDL-1.0 (OSI-approved, file-level copyleft) | `adk-rag/lancedb` → `lance-testing` → `pprof` | No obligation on this workspace's own sources. |

Neither `intel-mkl-src` nor `adk-vision-sam-codec` is enabled by any default,
`standard`, `enterprise`, or `full` feature tier.

---

## Review Cadence

This document is reviewed at each minor release. Run both supply-chain gates:

```bash
cargo audit
cargo deny check
```

`cargo audit` scans `Cargo.lock`; `cargo deny check` additionally enforces the
license allow-list, the registry allow-list, and the `quick-xml` and `zip` version
floors.
The accepted-advisory lists in [`.cargo/audit.toml`](../../.cargo/audit.toml) and
[`deny.toml`](../../deny.toml) are kept in sync — add the rationale here first.

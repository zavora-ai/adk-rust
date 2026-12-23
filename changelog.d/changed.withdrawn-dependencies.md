- **No withdrawn dependency versions in the lockfiles**: `serde`, `serde_core` and
  `serde_derive` 1.0.230, `pin-project-lite` 0.2.19, `owned_ttf_parser` 0.25.3 (with `ab_glyph` 0.2.33) and `libsais-rs`
  0.2.4 replace versions withdrawn from crates.io, and `cargo deny check advisories` fails on a
  withdrawn version.

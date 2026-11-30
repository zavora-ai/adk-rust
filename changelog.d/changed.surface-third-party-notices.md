- **`adk-surface` ships `THIRD-PARTY-NOTICES.md`** (`adk-surface`): the crate's prebuilt web
  home bundles React, three.js, the unified/remark Markdown stack and the Geist fonts; the
  notices file lists every package in that bundle with its version, license and license text,
  the SIL OFL-1.1 text the fonts require included. `npm run notices` in `adk-surface/web`
  regenerates it, and `npm run verify` fails when a dependency change leaves it stale. The
  crate's own license stays Apache-2.0.

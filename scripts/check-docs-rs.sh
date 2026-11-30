#!/usr/bin/env bash
# Builds each publishable crate's documentation the way docs.rs does: the nightly toolchain,
# `--cfg docsrs`, `DOCS_RS=1`, and the features, targets and rustdoc arguments the crate
# declares under `[package.metadata.docs.rs]`.
#
#   scripts/check-docs-rs.sh            # every crate
#   scripts/check-docs-rs.sh 2 6        # shard 2 of 6
#   scripts/check-docs-rs.sh --list     # print the commands and build nothing
#
# docs.rs fails a release on a build error, not on a rustdoc warning, so warnings are
# printed and do not fail this check.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

list_only=false
if [[ "${1:-}" == "--list" ]]; then
  list_only=true
  shift
fi
shard="${1:-1}"
shards="${2:-1}"

# shellcheck disable=SC2016 # the Python program is single-quoted on purpose
plan="$(cargo metadata --no-deps --format-version 1 | python3 -c '
import json, sys
shard, shards = int(sys.argv[1]), int(sys.argv[2])
packages = sorted(
    (p for p in json.load(sys.stdin)["packages"] if p.get("publish") != []),
    key=lambda p: p["name"],
)
for index, package in enumerate(packages):
    if index % shards != shard - 1:
        continue
    docs = ((package.get("metadata") or {}).get("docs") or {}).get("rs") or {}
    flags = []
    if docs.get("all-features"):
        flags.append("--all-features")
    if docs.get("no-default-features"):
        flags.append("--no-default-features")
    if docs.get("features"):
        flags += ["--features", ",".join(docs["features"])]
    flags += docs.get("cargo-args") or []
    kinds = {kind for target in package["targets"] for kind in target["kind"]}
    if kinds & {"lib", "proc-macro", "rlib"}:
        flags.append("--lib")
    else:
        binary = next(t["name"] for t in package["targets"] if "bin" in t["kind"])
        flags += ["--bin", binary]
    rustdoc = " ".join(docs.get("rustdoc-args") or [])
    # A pipe, not a tab: `read` collapses runs of whitespace separators, and the middle
    # field is usually empty.
    print(package["name"], rustdoc, " ".join(flags), sep="|")
' "$shard" "$shards")"

failed=()
while IFS='|' read -r name rustdoc_args flags; do
  [[ -z "$name" ]] && continue
  echo "==> docs.rs $name $flags"
  if $list_only; then
    continue
  fi
  # shellcheck disable=SC2086 # the flags are a word list by design
  if ! DOCS_RS=1 RUSTDOCFLAGS="--cfg docsrs $rustdoc_args" \
    cargo +nightly doc --no-deps -p "$name" $flags; then
    failed+=("$name")
  fi
done <<<"$plan"

if ((${#failed[@]})); then
  echo
  echo "docs.rs build would fail for: ${failed[*]}"
  exit 1
fi
echo "check-docs-rs: OK (shard $shard of $shards)"

#!/usr/bin/env python3
"""Check that every publishable crate's stability tier agrees between STABILITY.md and its README.

The "Crate Tiers" table in `STABILITY.md` assigns each publishable crate one tier. Each crate's
README states the same tier in a label under its title and badges, which crates.io renders on
the crate's page:

    > **Stability:** Beta — <reason>. See [STABILITY.md](https://github.com/zavora-ai/adk-rust/blob/main/STABILITY.md).

The check fails when a publishable crate (from `cargo metadata`) is missing from the table, when
the table names a crate that is not a publishable workspace member, when a README has no label
before its first `## ` section, more than one label, or a label without the absolute
`STABILITY.md` link, and when a label names a different tier from the table.

It also holds `.github/workflows/semver.yml` to the table: every Stable crate is in
`SEMVER_STABLE_CRATES`, checked strictly, every other publishable crate in `SEMVER_WARN_CRATES`,
and each `SEMVER_EXTRA_FEATURES` entry names a Stable crate and features that crate declares.
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TIERS = ("Stable", "Beta", "Experimental")
STABILITY_URL = "https://github.com/zavora-ai/adk-rust/blob/main/STABILITY.md"
TABLE_ROW = re.compile(r"^\|\s*`(?P<crate>[^`]+)`\s*\|\s*\*\*(?P<tier>[A-Za-z]+)\*\*\s*\|")
LABEL = re.compile(r"^> \*\*Stability:\*\* (?P<tier>[A-Za-z]+)\b")
SEMVER_WORKFLOW = ROOT / ".github" / "workflows" / "semver.yml"
# Crates cargo-semver-checks does not read: the umbrella only re-exports, and a proc-macro crate
# has no rustdoc JSON.
SEMVER_EXEMPT = frozenset({"adk-rust", "adk-rust-macros"})


def parse_tiers(text: str) -> tuple[dict[str, str], list[str]]:
    """The crate → tier map of the "Crate Tiers" section, and the problems found reading it."""
    errors: list[str] = []
    match = re.search(r"^## Crate Tiers\s*$(?P<body>.*?)(?=^#{2,3} )", text, re.MULTILINE | re.DOTALL)
    if match is None:
        return {}, ["STABILITY.md: no '## Crate Tiers' section with a table before the next heading"]
    tiers: dict[str, str] = {}
    for line in match.group("body").splitlines():
        row = TABLE_ROW.match(line)
        if row is None:
            continue
        crate, tier = row.group("crate"), row.group("tier")
        if tier not in TIERS:
            errors.append(f"STABILITY.md: `{crate}` has tier '{tier}'; use one of {', '.join(TIERS)}")
        if crate in tiers:
            errors.append(f"STABILITY.md: `{crate}` appears twice in the Crate Tiers table")
        tiers[crate] = tier
    if not tiers:
        errors.append("STABILITY.md: the Crate Tiers table has no rows")
    return tiers, errors


def readme_label(text: str) -> tuple[str | None, list[str]]:
    """The tier a README's label names, and the problems with the label.

    Only the head of the README counts: the lines before its first `## ` section. A label is a
    blockquote paragraph, so its continuation lines start with `>`.
    """
    lines = text.splitlines()
    head_end = next((i for i, line in enumerate(lines) if line.startswith("## ")), len(lines))
    found: list[tuple[str, str]] = []
    for i in range(head_end):
        match = LABEL.match(lines[i])
        if match is None:
            continue
        paragraph = [lines[i]]
        for follow in lines[i + 1 : head_end]:
            if not follow.startswith(">") or LABEL.match(follow):
                break
            paragraph.append(follow)
        found.append((match.group("tier"), " ".join(paragraph)))
    if not found:
        return None, ["no '> **Stability:** <tier>' label before the first '## ' section"]
    errors = []
    if len(found) > 1:
        errors.append(f"{len(found)} stability labels; keep one")
    tier, paragraph = found[0]
    if tier not in TIERS:
        errors.append(f"label names '{tier}'; use one of {', '.join(TIERS)}")
    if f"]({STABILITY_URL}" not in paragraph:
        errors.append(f"label does not link {STABILITY_URL}, the form crates.io can follow")
    return tier, errors


def publishable_packages() -> list[dict]:
    """The `cargo metadata` entry of each publishable workspace member."""
    output = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    # `publish` is null when the crate may go to any registry and [] for `publish = false`.
    return [package for package in json.loads(output)["packages"] if package.get("publish") != []]


def readme_path(package: dict) -> Path:
    """The README a package's manifest names."""
    return Path(package["manifest_path"]).parent / (package.get("readme") or "README.md")


def semver_env(text: str, key: str) -> str | None:
    """A top-level `env:` value of semver.yml, written on one line or as a `>-` block."""
    lines = text.splitlines()
    for i, line in enumerate(lines):
        if not line.startswith(f"  {key}:"):
            continue
        value = line[len(key) + 3 :].strip()
        if value != ">-":
            return value.strip('"')
        words = []
        for follow in lines[i + 1 :]:
            if not follow.startswith("    "):
                break
            words.append(follow.strip())
        return " ".join(words)
    return None


def check_semver(tiers: dict[str, str], features: dict[str, set[str]], workflow: str) -> list[str]:
    """Problems between the STABILITY.md tiers and the crate lists of semver.yml.

    `features` maps each publishable crate to the features its manifest declares.
    """
    errors: list[str] = []
    lists: dict[str, list[str]] = {}
    for key in ("SEMVER_STABLE_CRATES", "SEMVER_WARN_CRATES"):
        value = semver_env(workflow, key)
        if value is None:
            errors.append(f"semver.yml: no {key} in the workflow's env")
        lists[key] = (value or "").split()
        for crate, count in Counter(lists[key]).items():
            if count > 1:
                errors.append(f"semver.yml: `{crate}` appears {count} times in {key}")
    stable, warn = set(lists["SEMVER_STABLE_CRATES"]), set(lists["SEMVER_WARN_CRATES"])
    for crate in sorted((stable | warn) - features.keys()):
        errors.append(f"semver.yml: `{crate}` is not a publishable workspace member")
    for crate in sorted(features.keys() & tiers.keys() - SEMVER_EXEMPT):
        tier = tiers[crate]
        wanted, other = ("SEMVER_STABLE_CRATES", warn) if tier == "Stable" else ("SEMVER_WARN_CRATES", stable)
        if crate in other:
            errors.append(f"semver.yml: {tier} crate `{crate}` belongs in {wanted}, not the other list")
        elif crate not in set(lists[wanted]):
            errors.append(f"semver.yml: {tier} crate `{crate}` is missing from {wanted}")
    for crate in sorted((stable | warn) & SEMVER_EXEMPT):
        errors.append(f"semver.yml: cargo-semver-checks cannot read `{crate}`; remove it from the lists")
    for entry in (semver_env(workflow, "SEMVER_EXTRA_FEATURES") or "").split():
        crate, _, names = entry.partition("=")
        if crate not in stable:
            errors.append(f"semver.yml: SEMVER_EXTRA_FEATURES names `{crate}`, which is not in SEMVER_STABLE_CRATES")
            continue
        for name in names.split(","):
            if name not in features.get(crate, set()):
                errors.append(f"semver.yml: SEMVER_EXTRA_FEATURES gives `{crate}` the feature `{name}`, which it does not declare")
    return errors


def check(tiers: dict[str, str], readmes: dict[str, str | None]) -> list[str]:
    """Problems between the STABILITY.md tiers and the README text of each publishable crate.

    `readmes` maps each publishable crate to its README text, or `None` when it has none.
    """
    errors: list[str] = []
    for crate in sorted(readmes.keys() - tiers.keys()):
        errors.append(f"STABILITY.md: publishable crate `{crate}` is missing from the Crate Tiers table")
    for crate in sorted(tiers.keys() - readmes.keys()):
        errors.append(f"STABILITY.md: `{crate}` is not a publishable workspace member; remove its row")
    for crate in sorted(readmes.keys() & tiers.keys()):
        text = readmes[crate]
        if text is None:
            errors.append(f"{crate}: no README to carry the stability label")
            continue
        tier, problems = readme_label(text)
        errors.extend(f"{crate}/README.md: {problem}" for problem in problems)
        if tier is not None and tier in TIERS and tier != tiers[crate]:
            errors.append(f"{crate}/README.md: label says {tier}, STABILITY.md says {tiers[crate]}")
    return errors


def main() -> int:
    tiers, errors = parse_tiers((ROOT / "STABILITY.md").read_text(encoding="utf-8"))
    packages = publishable_packages()
    readmes = {
        package["name"]: path.read_text(encoding="utf-8") if (path := readme_path(package)).is_file() else None
        for package in packages
    }
    errors += check(tiers, readmes)
    features = {package["name"]: set(package["features"]) for package in packages}
    errors += check_semver(tiers, features, SEMVER_WORKFLOW.read_text(encoding="utf-8"))
    if errors:
        print("stability labels: STABILITY.md, the crate READMEs and semver.yml disagree", file=sys.stderr)
        for error in errors:
            print(f"  {error}", file=sys.stderr)
        return 1
    counts = Counter(tiers[crate] for crate in readmes)
    summary = ", ".join(f"{counts[tier]} {tier}" for tier in TIERS)
    print(f"stability labels ok: {len(readmes)} crates ({summary})")
    return 0


if __name__ == "__main__":
    sys.exit(main())

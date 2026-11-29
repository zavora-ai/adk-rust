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


def publishable_crates() -> dict[str, Path]:
    """Each publishable workspace member and the README its manifest names."""
    output = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    crates: dict[str, Path] = {}
    for package in json.loads(output)["packages"]:
        # `publish` is null when the crate may go to any registry and [] for `publish = false`.
        if package.get("publish") == []:
            continue
        manifest_dir = Path(package["manifest_path"]).parent
        readme = package.get("readme") or "README.md"
        crates[package["name"]] = manifest_dir / readme
    return crates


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
    readmes = {
        crate: path.read_text(encoding="utf-8") if path.is_file() else None
        for crate, path in publishable_crates().items()
    }
    errors += check(tiers, readmes)
    if errors:
        print("stability labels: STABILITY.md and the crate READMEs disagree", file=sys.stderr)
        for error in errors:
            print(f"  {error}", file=sys.stderr)
        return 1
    counts = Counter(tiers[crate] for crate in readmes)
    summary = ", ".join(f"{counts[tier]} {tier}" for tier in TIERS)
    print(f"stability labels ok: {len(readmes)} crates ({summary})")
    return 0


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Fail when an example names a model the catalog lists as retired.

The retired IDs come from `ModelCatalogEntry::obsolete(provider, id, ModelLifecycle::Retired, ...)`
rows in `adk-model/src/catalog.rs`, so a model retired there is caught here without a second list.
The scan covers every tracked file under `examples/` and each crate's `examples/` directory. A line
that points a client at a scripted server (`with_base_url`) is skipped: it never reaches the
provider, so the model ID there is only a label.

Usage: scripts/check-retired-models.sh
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CATALOG = ROOT / "adk-model" / "src" / "catalog.rs"
SUFFIXES = {".rs", ".toml", ".md", ".yaml", ".yml", ".json", ".example"}
RETIRED_ROW = re.compile(
    r'ModelCatalogEntry::obsolete\(\s*"[^"]+",\s*"([^"]+)",\s*ModelLifecycle::Retired'
)
# A quoted, backticked or shell-assigned (`VAR=id`) model ID, with or without the `models/` prefix.
MODEL_ID = re.compile(r'(?:["`]|=)(?:models/)?([A-Za-z0-9][A-Za-z0-9.\-]*)(?=["`]|\s|$)')
SCRIPTED = "with_base_url"


def retired_ids(catalog: str) -> set[str]:
    """The model IDs the catalog lists as retired."""
    return set(RETIRED_ROW.findall(catalog))


def example_files() -> list[Path]:
    """Every tracked example file the scan reads."""
    listed = subprocess.run(
        ["git", "ls-files", "--", "examples", "*/examples/*"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=True,
    ).stdout.split()
    return [ROOT / path for path in listed if Path(path).suffix in SUFFIXES or path.endswith(".env.example")]


def findings(retired: set[str], path: str, text: str) -> list[str]:
    """One message per retired model ID a file names outside a scripted-server line."""
    found = []
    for number, line in enumerate(text.splitlines(), 1):
        if SCRIPTED in line:
            continue
        for model in MODEL_ID.findall(line):
            if model in retired:
                found.append(f"{path}:{number}: `{model}` is retired in adk-model/src/catalog.rs")
    return found


def main() -> int:
    retired = retired_ids(CATALOG.read_text(encoding="utf-8"))
    if not retired:
        print("error: no retired rows parsed from adk-model/src/catalog.rs; update RETIRED_ROW")
        return 1
    errors = []
    for path in example_files():
        try:
            text = path.read_text(encoding="utf-8")
        except (OSError, UnicodeDecodeError):
            continue
        errors.extend(findings(retired, str(path.relative_to(ROOT)), text))
    if errors:
        print("Examples name retired models; use the catalog's replacement:")
        for error in errors:
            print(f"  {error}")
        return 1
    print(f"examples: no retired model among {len(retired)} retired catalog IDs")
    return 0


if __name__ == "__main__":
    sys.exit(main())

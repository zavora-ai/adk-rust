"""Focused tests for the STABILITY.md and README label check in `check-stability-labels.py`."""

from __future__ import annotations

import importlib.util
import unittest
from pathlib import Path


SCRIPT = Path(__file__).resolve().parents[1] / "check-stability-labels.py"
SPEC = importlib.util.spec_from_file_location("check_stability_labels", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
CHECK = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECK)

URL = CHECK.STABILITY_URL
TABLE = """# Stability

## Crate Tiers

| Crate | Tier | Notes |
|-------|------|-------|
| `adk-core` | **Stable** | Core traits |
| `adk-kernel` | **Beta** | Agent kernel |

### Beta Crate Rationale

| `adk-ignored` | **Stable** | A row outside the Crate Tiers section |
"""


def readme(label: str) -> str:
    return f"# crate\n\n[![Crates.io](https://img.shields.io/crates/v/crate.svg)](x)\n\n{label}\n\n## Overview\n"


class ParseTiersTests(unittest.TestCase):
    """Covers reading the Crate Tiers table."""

    def test_reads_only_the_crate_tiers_section(self) -> None:
        tiers, errors = CHECK.parse_tiers(TABLE)
        self.assertEqual((tiers, errors), ({"adk-core": "Stable", "adk-kernel": "Beta"}, []))

    def test_rejects_an_unknown_tier_and_a_duplicate_row(self) -> None:
        text = TABLE.replace("**Beta**", "**Alpha**")
        text = text.replace("| `adk-kernel`", "| `adk-core` | **Stable** | Again |\n| `adk-kernel`")
        _, errors = CHECK.parse_tiers(text)
        self.assertEqual(len(errors), 2)

    def test_a_missing_section_is_an_error(self) -> None:
        self.assertEqual(CHECK.parse_tiers("# Stability\n")[0], {})

    def test_the_real_table_parses(self) -> None:
        tiers, errors = CHECK.parse_tiers((CHECK.ROOT / "STABILITY.md").read_text(encoding="utf-8"))
        self.assertEqual(errors, [])
        self.assertTrue(set(tiers.values()) <= set(CHECK.TIERS))


class ReadmeLabelTests(unittest.TestCase):
    """Covers finding and validating the README label."""

    def test_a_wrapped_label_with_the_link(self) -> None:
        text = readme(f"> **Stability:** Beta — a reason that wraps\n> onto a second line. See [STABILITY.md]({URL}).")
        self.assertEqual(CHECK.readme_label(text), ("Beta", []))

    def test_a_missing_label(self) -> None:
        tier, errors = CHECK.readme_label(readme("Plain text."))
        self.assertIsNone(tier)
        self.assertEqual(len(errors), 1)

    def test_a_label_after_the_first_section_does_not_count(self) -> None:
        text = f"# crate\n\n## Overview\n\n> **Stability:** Stable — x. See [STABILITY.md]({URL}).\n"
        self.assertIsNone(CHECK.readme_label(text)[0])

    def test_a_relative_link_is_rejected(self) -> None:
        tier, errors = CHECK.readme_label(readme("> **Stability:** Stable — x. See [STABILITY.md](../STABILITY.md)."))
        self.assertEqual((tier, len(errors)), ("Stable", 1))

    def test_two_labels_are_rejected(self) -> None:
        label = f"> **Stability:** Stable — x. See [STABILITY.md]({URL})."
        tier, errors = CHECK.readme_label(readme(f"{label}\n\n{label}"))
        self.assertEqual((tier, len(errors)), ("Stable", 1))


class CheckTests(unittest.TestCase):
    """Covers comparing the table with the crates and their labels."""

    def setUp(self) -> None:
        self.tiers = {"adk-core": "Stable", "adk-kernel": "Beta"}
        self.label = "> **Stability:** {tier} — x. See [STABILITY.md](" + URL + ")."

    def readmes(self, **tiers: str) -> dict[str, str | None]:
        return {crate.replace("_", "-"): readme(self.label.format(tier=tier)) for crate, tier in tiers.items()}

    def test_agreeing_labels_pass(self) -> None:
        self.assertEqual(CHECK.check(self.tiers, self.readmes(adk_core="Stable", adk_kernel="Beta")), [])

    def test_a_different_tier_fails(self) -> None:
        errors = CHECK.check(self.tiers, self.readmes(adk_core="Stable", adk_kernel="Experimental"))
        self.assertEqual(errors, ["adk-kernel/README.md: label says Experimental, STABILITY.md says Beta"])

    def test_a_crate_missing_from_the_table_fails(self) -> None:
        readmes = self.readmes(adk_core="Stable", adk_kernel="Beta", adk_new="Beta")
        errors = CHECK.check(self.tiers, readmes)
        self.assertEqual(errors, ["STABILITY.md: publishable crate `adk-new` is missing from the Crate Tiers table"])

    def test_a_row_for_a_removed_crate_fails(self) -> None:
        errors = CHECK.check(self.tiers, self.readmes(adk_core="Stable"))
        self.assertEqual(errors, ["STABILITY.md: `adk-kernel` is not a publishable workspace member; remove its row"])

    def test_a_crate_without_a_readme_fails(self) -> None:
        readmes = self.readmes(adk_core="Stable")
        readmes["adk-kernel"] = None
        self.assertEqual(CHECK.check(self.tiers, readmes), ["adk-kernel: no README to carry the stability label"])


WORKFLOW = """env:
  SEMVER_RELEASE_TYPE: minor
  SEMVER_STABLE_CRATES: >-
    adk-core
    adk-model
  SEMVER_WARN_CRATES: "adk-kernel"
  SEMVER_EXTRA_FEATURES: >-
    adk-model=openai,anthropic

jobs:
"""


class CheckSemverTests(unittest.TestCase):
    """Covers holding semver.yml's crate lists to the Crate Tiers table."""

    def setUp(self) -> None:
        self.tiers = {"adk-core": "Stable", "adk-model": "Stable", "adk-kernel": "Beta", "adk-rust": "Stable"}
        self.features = {
            "adk-core": set(),
            "adk-model": {"gemini", "openai", "anthropic"},
            "adk-kernel": set(),
            "adk-rust": {"full"},
        }

    def test_reads_one_line_and_block_values(self) -> None:
        self.assertEqual(CHECK.semver_env(WORKFLOW, "SEMVER_RELEASE_TYPE"), "minor")
        self.assertEqual(CHECK.semver_env(WORKFLOW, "SEMVER_STABLE_CRATES"), "adk-core adk-model")
        self.assertEqual(CHECK.semver_env(WORKFLOW, "SEMVER_WARN_CRATES"), "adk-kernel")
        self.assertIsNone(CHECK.semver_env(WORKFLOW, "SEMVER_MISSING"))

    def test_lists_that_follow_the_table_pass(self) -> None:
        self.assertEqual(CHECK.check_semver(self.tiers, self.features, WORKFLOW), [])

    def test_a_stable_crate_left_out_or_warn_only_fails(self) -> None:
        missing = WORKFLOW.replace("    adk-model\n", "")
        self.assertIn(
            "semver.yml: Stable crate `adk-model` is missing from SEMVER_STABLE_CRATES",
            CHECK.check_semver(self.tiers, self.features, missing),
        )
        warn_only = WORKFLOW.replace("    adk-model\n", "").replace('"adk-kernel"', '"adk-kernel adk-model"')
        self.assertIn(
            "semver.yml: Stable crate `adk-model` belongs in SEMVER_STABLE_CRATES, not the other list",
            CHECK.check_semver(self.tiers, self.features, warn_only),
        )

    def test_a_beta_crate_checked_strictly_fails(self) -> None:
        strict = WORKFLOW.replace("    adk-model\n", "    adk-model\n    adk-kernel\n")
        self.assertEqual(
            CHECK.check_semver(self.tiers, self.features, strict),
            ["semver.yml: Beta crate `adk-kernel` belongs in SEMVER_WARN_CRATES, not the other list"],
        )

    def test_an_unknown_crate_or_feature_and_an_exempt_crate_fail(self) -> None:
        text = WORKFLOW.replace("adk-model=openai,anthropic", "adk-model=openai,bedrock adk-kernel=x")
        text = text.replace('"adk-kernel"', '"adk-kernel adk-gone adk-rust"')
        self.assertEqual(
            CHECK.check_semver(self.tiers, self.features, text),
            [
                "semver.yml: `adk-gone` is not a publishable workspace member",
                "semver.yml: cargo-semver-checks cannot read `adk-rust`; remove it from the lists",
                "semver.yml: SEMVER_EXTRA_FEATURES gives `adk-model` the feature `bedrock`, which it does not declare",
                "semver.yml: SEMVER_EXTRA_FEATURES names `adk-kernel`, which is not in SEMVER_STABLE_CRATES",
            ],
        )

    def test_the_real_workflow_names_every_crate_of_the_table(self) -> None:
        text = CHECK.SEMVER_WORKFLOW.read_text(encoding="utf-8")
        tiers, _ = CHECK.parse_tiers((CHECK.ROOT / "STABILITY.md").read_text(encoding="utf-8"))
        named = set(CHECK.semver_env(text, "SEMVER_STABLE_CRATES").split())
        stable = {crate for crate, tier in tiers.items() if tier == "Stable"} - CHECK.SEMVER_EXEMPT
        self.assertEqual(named, stable)


if __name__ == "__main__":
    unittest.main()

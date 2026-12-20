"""Focused tests for the retired-model example check in `check-retired-models.py`."""

from __future__ import annotations

import importlib.util
import unittest
from pathlib import Path


SCRIPT = Path(__file__).resolve().parents[1] / "check-retired-models.py"
SPEC = importlib.util.spec_from_file_location("check_retired_models", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
CHECK = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECK)

CATALOG = """
    ModelCatalogEntry::active("openai", "gpt-6.2-sol", ModelRole::Default),
    ModelCatalogEntry::obsolete(
        "openai",
        "gpt-5-mini",
        ModelLifecycle::Retired,
        "gpt-6.1-terra",
        Some("2026-12-11"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-2.5-flash",
        ModelLifecycle::Deprecated,
        "gemini-3.5-flash-lite",
        Some("2026-12-01"),
    ),
"""


class RetiredIdsTests(unittest.TestCase):
    def test_only_retired_rows_are_read(self) -> None:
        self.assertEqual(CHECK.retired_ids(CATALOG), {"gpt-5-mini"})

    def test_the_real_catalog_has_retired_rows(self) -> None:
        catalog = (CHECK.ROOT / "adk-model" / "src" / "catalog.rs").read_text(encoding="utf-8")
        self.assertIn("gpt-5-mini", CHECK.retired_ids(catalog))


class FindingsTests(unittest.TestCase):
    RETIRED = {"gpt-5-mini", "gemini-2.5-flash-preview-tts"}

    def test_quoted_backticked_prefixed_and_assigned_ids_are_found(self) -> None:
        text = "\n".join(
            [
                'let model = OpenAIConfig::new(key, "gpt-5-mini");',
                "The default is `gpt-5-mini`.",
                'Gemini::with_model(key, "models/gemini-2.5-flash-preview-tts".to_string())',
                "GRAPH_MODEL=gpt-5-mini",
            ]
        )
        self.assertEqual(
            CHECK.findings(self.RETIRED, "x.rs", text),
            [
                "x.rs:1: `gpt-5-mini` is retired in adk-model/src/catalog.rs",
                "x.rs:2: `gpt-5-mini` is retired in adk-model/src/catalog.rs",
                "x.rs:3: `gemini-2.5-flash-preview-tts` is retired in adk-model/src/catalog.rs",
                "x.rs:4: `gpt-5-mini` is retired in adk-model/src/catalog.rs",
            ],
        )

    def test_a_scripted_server_line_and_a_longer_id_are_not_findings(self) -> None:
        text = "\n".join(
            [
                'DeepSeekConfig::new("k", "gpt-5-mini").with_base_url(base)',
                'OpenAIConfig::new(key, "gpt-5-mini-2026")',
            ]
        )
        self.assertEqual(CHECK.findings(self.RETIRED, "x.rs", text), [])


if __name__ == "__main__":
    unittest.main()

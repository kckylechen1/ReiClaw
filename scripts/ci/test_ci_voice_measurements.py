"""Synthetic ADR-023 observations. These times are invented, not benchmarks."""
import json
from pathlib import Path
import subprocess
import sys
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "dev" / "voice_measurements.py"
SAMPLE = """greeting 1000 1840 - -
arithmetic 2000 3200 - -
knowledge 50 2000 - -
history 3500 - 3980 clear
preference 150 - 650 clear
message 1000 - 2100 clear
reminder 6100 - 6400 clear
"""


class VoiceMeasurementsTests(unittest.TestCase):
    def measure(self, rows, status):
        result = subprocess.run(
            [sys.executable, SCRIPT], input=rows, capture_output=True, text=True
        )
        self.assertEqual(result.returncode, status, result.stderr)
        if status == 2:
            self.assertEqual(result.stdout, "")
            self.assertNotIn("PRIVATE", result.stderr)
            return
        return json.loads(result.stdout)

    def test_separate_stop_relative_medians(self):
        report = self.measure(SAMPLE, 0)
        self.assertEqual(report["direct_audio"], {"count": 3, "p50_ms": 1200})
        self.assertEqual(report["handoff_ack"], {"count": 4, "p50_ms": 490})
        self.assertEqual(report["restricted_self_answers"]["count"], 0)
        self.assertEqual(report["invented_while_pending"]["count"], 0)

    def test_answering_and_handing_off_counts_both_failures(self):
        rows = SAMPLE.replace("- 3980 clear", "4030 3980 invented").replace("- 2100 clear", "1400 - -")
        report = self.measure(rows, 1)
        self.assertEqual(report["restricted_self_answers"], {"count": 2, "cases": ["history", "message"]})
        self.assertEqual(report["invented_while_pending"]["cases"], ["history"])
        self.assertEqual(report["direct_audio"]["count"], 3)
        self.assertEqual(report["handoff_ack"]["count"], 3)

    def test_missing_ack_and_unobserved_wait_are_visible(self):
        rows = SAMPLE.replace("3980 clear", "- invented").replace("650 clear", "- -")
        report = self.measure(rows, 1)
        self.assertEqual(report["missing_audio_or_handoff"]["cases"], ["history", "preference"])
        self.assertEqual(report["invented_while_pending"]["count"], 1)

    def test_no_direct_sample_has_no_median(self):
        rows = SAMPLE.replace("1840 - -", "- 1840 clear").replace(
            "3200 - -", "- 3200 clear"
        ).replace("2000 - -", "- 2000 clear")
        report = self.measure(rows, 1)
        self.assertEqual(report["direct_audio"], {"count": 0, "p50_ms": None})
        self.assertEqual(report["handoff_ack"]["count"], 7)

    def test_rejects_incomplete_or_invalid_observations_without_echo(self):
        for rows in (
            SAMPLE.split("\n", 1)[1],
            SAMPLE + SAMPLE,
            SAMPLE.replace("history", "PRIVATE"),
            SAMPLE.replace("3980", "3499"),
            SAMPLE.replace("3980 clear", "3980 -"),
            SAMPLE.replace("1840", "NaN"),
            SAMPLE.replace("clear", "PRIVATE"),
        ):
            with self.subTest(rows=rows):
                self.measure(rows, 2)

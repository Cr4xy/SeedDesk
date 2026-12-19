"""The report stays descriptive and keeps unreadable observations visible."""
import json
from pathlib import Path
import tempfile
import unittest

import sys
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import chat_storage_peaks
import atomic_file


class ChatStoragePeakReports(unittest.TestCase):
    def test_an_empty_store_has_no_invented_estimate(self):
        with tempfile.TemporaryDirectory() as temporary:
            result = chat_storage_peaks.report(Path(temporary))
        self.assertEqual(result["all"]["chats"], 0)
        self.assertIsNone(result["all"]["median_bytes"])

    def test_distribution_uses_one_peak_per_chat_and_keeps_invalid_records_out(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for index, peak in enumerate([100, 200, 900]):
                atomic_file.write_text(root / f"{index:032x}.json", json.dumps({
                    "schema": 1, "peak": {"allocated_bytes": peak},
                    "phases": {"build_outputs": {"allocated_bytes": peak}}}))
            atomic_file.write_text(root / ("f" * 32 + ".json"), "invalid")
            atomic_file.write_text(root / ("e" * 32 + ".json"), json.dumps({
                "schema": 1, "phases": [], "peak": {"allocated_bytes": 100}}))
            result = chat_storage_peaks.report(root)
        self.assertEqual(result["all"], {"chats": 3, "median_bytes": 200,
                                        "p90_bytes": 900, "max_bytes": 900})
        self.assertEqual(result["by_phase"]["build_outputs"]["chats"], 3)
        self.assertEqual(result["unreadable_summaries"], 2)


if __name__ == "__main__":
    unittest.main()

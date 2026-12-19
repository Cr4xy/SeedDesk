"""Exercise the fixed printer administration helper against controlled doubles.

The helper speaks ordinary CUPS administration to the scheduler. These tests
neither authorize nor contact a service; the VM printing case covers a real
scheduler. Run through the independent root component job and its pool entry
point.
"""

from __future__ import annotations

import sys
from pathlib import Path
import unittest

sys.path[:0] = [str(Path(__file__).resolve().parents[1] / "printing")]

import admin_v1
import printing_helper_fixture as helper_tests


class AdministrationHelpers(unittest.TestCase):
    def test_fixed_helper_contracts(self) -> None:
        self.assertGreaterEqual(helper_tests.run(admin_v1), 10)


if __name__ == "__main__":
    unittest.main()

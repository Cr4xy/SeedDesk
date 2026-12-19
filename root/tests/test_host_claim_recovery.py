"""Run the installed recovery fixture without account-source imports."""
from pathlib import Path
import subprocess
import unittest
class ClaimRecoveryTests(unittest.TestCase):
    def test_unknown_host_recovery_requires_unique_current_configured_native_claims(self):
        here = Path(__file__).resolve().parent
        result = subprocess.run(["/usr/bin/python3", "-I", "-B", str(here / "check_claim_recovery.py"), str(here.parents[1])],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)

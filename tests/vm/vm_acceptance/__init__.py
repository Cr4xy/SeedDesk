from pathlib import Path
import os
import sys

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
sys.path.insert(0, os.fspath(ROOT / "tests/vm"))

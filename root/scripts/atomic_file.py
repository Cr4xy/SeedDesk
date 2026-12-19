"""Publish a file whole: re-exports root/package/power/atomic_file.py for root scripts."""
from __future__ import annotations

# fixture-dependency: root/package/power/atomic_file.py
import importlib.util
from pathlib import Path
import sys

_SPEC = importlib.util.spec_from_file_location(
    "_seeddesk_root_atomic_file",
    Path(__file__).resolve().parents[1] / "package/power/atomic_file.py",
)
if _SPEC is None or _SPEC.loader is None:
    raise ImportError("could not load root/package/power/atomic_file.py")
_IMPL = importlib.util.module_from_spec(_SPEC)
sys.modules[_SPEC.name] = _IMPL
try:
    _SPEC.loader.exec_module(_IMPL)
except BaseException:
    sys.modules.pop(_SPEC.name, None)
    raise

replacing = _IMPL.replacing
write_bytes = _IMPL.write_bytes
write_text = _IMPL.write_text

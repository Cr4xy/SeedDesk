"""Setup-owned launch lock and its unchanged advisory context format.

Only the root setup operation is available here; no gate code is imported.
The kernel flock remains the exclusion authority and is explicitly unlocked.
"""
from __future__ import annotations

from enum import Enum
import importlib.util
from pathlib import Path
import sys


class LockPurpose(str, Enum):
    LAUNCHER_LAUNCH = "launcher_launch"


def _load_core():
    here = Path(__file__).resolve()
    core_path = here.with_name("lock_context_core.py")
    if (
        not core_path.is_file()
        and len(here.parents) >= 2
        and here.parent.name == "setup"
        and here.parents[1].name == "root"
    ):
        core_path = here.parents[1] / "package/power/lock_context.py"
    spec = importlib.util.spec_from_file_location("_seeddesk_setup_lock_context_core", core_path)
    if spec is None or spec.loader is None:
        raise ImportError(f"could not load {core_path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    try:
        spec.loader.exec_module(module)
    except BaseException:
        sys.modules.pop(spec.name, None)
        raise
    return module


globals().update(_load_core().bind_purpose(LockPurpose))
del _load_core

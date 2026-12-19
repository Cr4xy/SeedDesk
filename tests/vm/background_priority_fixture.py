"""Stand in for host enrollment only when replacing QEMU with a child (real affinity/lifetime still
run; proves nothing about enrollment). Scope to the fake process and check recorded PID calls when
needed.
"""
from unittest.mock import patch
from vm_acceptance.core import require_background_work_process_priority


def fake_background_priority(module):
    # A test can keep several fake children alive in nested fixture scopes.
    # Specify the original verifier, never the stand-in already on the alias.
    return patch.object(module, "require_background_work_process_priority",
                        autospec=require_background_work_process_priority)

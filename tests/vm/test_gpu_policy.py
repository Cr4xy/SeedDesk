from pathlib import Path
import json
import sys
from types import SimpleNamespace
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
from vm_acceptance import full_media_fixture_backend as backend
from vm_acceptance.operation import Deadline, ObservationAuthority


class GpuPolicyEvidenceTests(unittest.TestCase):
    def test_policy_and_actual_rendering_device_are_both_required(self):
        policy = {"event": "gpu_policy", "policy": "render-throughput"}
        rendering = {"event": "compositor_gpu_selected", "render": "renderD129", "scanout": "card0"}
        for records, accepted in (([policy, rendering], True), ([], False),
                                  ([policy], False), ([rendering], False),
                                  ([policy, {"event": "compositor_gpu_selected", "scanout": "card0"}], False),
                                  ([policy, rendering, {"event": "gpu_policy", "policy": "low-power"}], False)):
            with self.subTest(records=records):
                output = "a non-JSON driver line\n" + "\n".join(json.dumps({"fields": record}) for record in records)
                guest = SimpleNamespace(observation_authority=ObservationAuthority(),
                                        ssh=mock.Mock(return_value=SimpleNamespace(stdout=output)))
                owner = backend.GuestMediaHardwareFixtures(guest)
                with mock.patch.object(backend, "verify_a_render_device_decision_was_recorded") as check:
                    if accepted:
                        owner.check_render_device(deadline=Deadline.after(10))
                    else:
                        with self.assertRaises(AssertionError):
                            owner.check_render_device(deadline=Deadline.after(10))
                    check.assert_called_once_with(guest)
                    guest.ssh.assert_called_once()

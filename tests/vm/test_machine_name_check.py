"""Guards scripts/machine_name_check.py (run by make tree-check). Linux shares the abstract Unix
socket namespace machine-wide, so tests binding or connecting fixed abstract names collide unless an
exemption comment explains why no concurrent run can bind it.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import (
    ListedCheckContractMixin, ScannedPathsContractMixin, TreeCheckContractMixin, UnreadableFileContractMixin,
)
import machine_name_check  # noqa: E402
from machine_name_check import MARKER  # noqa: E402

PATH = "tests/vm/test_socket_fixture.py"


class TheCheckerFindsFixedMachineNames(
    TreeCheckContractMixin, ScannedPathsContractMixin, UnreadableFileContractMixin,
    ListedCheckContractMixin, unittest.TestCase
):
    check_module = machine_name_check
    default_path = PATH
    scanned_cases = [([PATH, "scripts/sdscheduler_client.py", "scripts/test_jobs.py", "README.md"], [PATH])]
    unreadable_samples = (b"def f(:\n    sock.bind('\\0fixed')\n",)
    listed_two_sites_source = '''
        def listen(listener):
            listener.bind("\\0seeddesk-one")
            listener.connect("\\0seeddesk-two")
        '''
    listed_two_sites_lines = "3, 4"
    listed_count_label = "fixed machine-wide names"
    listed_self_path = "scripts/machine_name_check.py"

    def test_a_fixed_abstract_socket_name_by_value_or_variable_is_refused(self):
        self.assertEqual(self.found('''
            import socket
            ADDR = bytes.fromhex("00666978")
            class SocketTests:
                def setUp(self):
                    self.root, self.address = make_root(), "\\0" + "fixture" * 2
                def listen(self, listener, client):
                    local = "\\0seeddesk-local".encode()
                    listener.bind(self.address)
                    listener.bind(local)
                    listener.bind(ADDR)
                    client.connect(bytes("\\0encoded", "utf-8"))
                    client.connect_ex(b"\\x00seeddesk-" + b"fixture")
                    client.connect_ex(f"\\0fixture")
            '''), ['listener.bind(self.address)',
                   'listener.bind(local)',
                   'listener.bind(ADDR)',
                   'client.connect(bytes("\\0encoded", "utf-8"))',
                   'client.connect_ex(b"\\x00seeddesk-" + b"fixture")',
                   'client.connect_ex(f"\\0fixture")'])

    def test_dynamic_abstract_names_and_other_socket_addresses_are_no_finding(self):
        self.assertEqual(self.found('''
            import secrets
            class SocketTests:
                def setUp(self):
                    self.token = secrets.token_hex(16)
                    self.address = "\\0seeddesk-" + self.token
                def listen(self, listener, client, token):
                    listener.bind(str(self.root / "service.sock"))
                    listener.bind("\\0seeddesk-" + token)
                    listener.bind(f"\\0seeddesk-{secrets.token_hex(16)}")
                    client.connect(self.address)
                    client.connect(("127.0.0.1", 0))
                    other.bind(resolved)
                    other.bind("plain-name")
            '''), [])

    def test_a_site_saying_why_nothing_binds_the_name_is_accepted_and_needs_a_reason(self):
        self.assertEqual(self.found(f'''
            def listen(listener):
                address = "\\0seeddesk-standin"
                # {MARKER} stand-in listener never opens a real socket
                listener.bind(address)
                listener.connect(address)  # {MARKER} same stand-in
            '''), [])
        # A mark without a reason, or one separated from the call by code, is no exemption.
        self.assertEqual(self.found(f'''
            def listen(listener):
                address = "\\0seeddesk-standin"
                # {MARKER}
                listener.bind(address)
                # {MARKER} a reason, but not for this line
                unrelated = 1
                listener.connect(address)
            '''), ["listener.bind(address)",
                   "listener.connect(address)"])


if __name__ == "__main__":
    unittest.main()

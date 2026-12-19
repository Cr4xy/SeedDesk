"""Wayland assigns opcodes by XML document order even with a "since" attribute, so new
requests/events may only be appended to preserve wire ABI for repository apps built against older
protocol editions.
"""

import contextlib
import io
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import app_catalog  # noqa: E402
from wayland_protocol_policy import (  # noqa: E402
    WaylandProtocolVersionError,
    validate_wayland_protocol_versions,
)
import atomic_file


class WaylandProtocolVersionTests(unittest.TestCase):
    def test_repository_protocol_editions_preserve_their_wire_abi(self) -> None:
        validate_wayland_protocol_versions(ROOT)

    def test_inserting_a_later_request_before_an_old_one_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "protocols").mkdir()
            protocol = root / "protocols/seeddesk-example-v1.xml"
            atomic_file.write_text(protocol,
                '<protocol name="seeddesk_example_v1">\n'
                '  <interface name="seeddesk_example_v1" version="2">\n'
                '    <request name="old_first"/>\n'
                '    <request name="new_middle" since="2"/>\n'
                '    <request name="old_last"/>\n'
                "  </interface>\n"
                "</protocol>\n",
                encoding="utf-8",
            )
            with self.assertRaisesRegex(
                WaylandProtocolVersionError, "wire opcode order"
            ):
                validate_wayland_protocol_versions(root)

    def test_a_shared_app_crates_client_copy_is_held_to_the_broker_protocol(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "protocols").mkdir()
            (root / "crates/apps/shared").mkdir(parents=True)
            broker = ('<protocol name="seeddesk_example_v1">\n'
                      '  <interface name="seeddesk_example_v1" version="1">\n'
                      '    <request name="ask"/>\n'
                      "  </interface>\n"
                      "</protocol>\n")
            atomic_file.write_text(root / "protocols/seeddesk-example-v1.xml", broker, encoding="utf-8")
            client = root / "crates/apps/shared/seeddesk-example-v1.xml"
            atomic_file.write_text(client, broker, encoding="utf-8")
            validate_wayland_protocol_versions(root)
            atomic_file.write_text(client, broker.replace("seeddesk_example_v1\" version", "seeddesk_other_v1\" version"),
                                   encoding="utf-8")
            with self.assertRaisesRegex(WaylandProtocolVersionError, "client protocol .* has interface 'seeddesk_other_v1'"):
                validate_wayland_protocol_versions(root)

    def test_the_app_only_gate_enforces_the_protocol_policy(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "protocols").mkdir()
            atomic_file.write_text(root / "protocols/seeddesk-example-v1.xml",
                '<protocol name="seeddesk_example_v1">\n'
                '  <interface name="seeddesk_example_v1" version="2">\n'
                '    <event name="old_first"/>\n'
                '    <event name="new_middle" since="2"/>\n'
                '    <event name="old_last"/>\n'
                "  </interface>\n"
                "</protocol>\n",
                encoding="utf-8",
            )
            arguments = SimpleNamespace(
                root=root,
                target_directory=root / "target",
                command="validate",
            )
            errors = io.StringIO()
            with (
                mock.patch.object(app_catalog, "validate_license_policy"),
                contextlib.redirect_stderr(errors),
            ):
                self.assertEqual(app_catalog._run(arguments), 1)
            self.assertIn("wire opcode order", errors.getvalue())

"""Holds seeddesk-app-ui's Point protocol copy in sync with the desktop's so apps cannot use an old
edition. Behavior and frame-stall checks live in app tests and scripts/test_job_apps.py probe.
"""

from pathlib import Path
import unittest
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[2]


def wire_shape(interface):
    return [(element.tag, tuple(sorted(element.attrib.items())),
             [tuple(sorted(arg.attrib.items())) for arg in element.findall("arg")])
            for element in interface if element.tag in ("request", "event")]


class RepositoryAppInventoryTests(unittest.TestCase):
    def test_the_shared_client_copy_preserves_the_provider_wire_contract(self):
        protocol = ET.parse(ROOT / "protocols/seeddesk-widget-inspector-v1.xml")
        expected = {item.attrib["name"]: item for item in protocol.findall("interface")}
        actual = ET.parse(ROOT / "crates/apps/seeddesk-app-ui/seeddesk-widget-inspector-v1.xml")
        interfaces = {item.attrib["name"]: item for item in actual.findall("interface")}
        for name in ("seeddesk_widget_inspector_manager_v1", "seeddesk_widget_inspector_v1"):
            with self.subTest(interface=name):
                self.assertEqual(interfaces[name].attrib["version"], expected[name].attrib["version"])
                self.assertEqual(wire_shape(interfaces[name]), wire_shape(expected[name]))

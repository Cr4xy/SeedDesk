"""Tests scripts/bypassed_constructor_check.py (run by make tree-check), which caps __new__
manual-attribute sites per file because adding a product attribute breaks them with AttributeError.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ListedCheckContractMixin, TreeCheckContractMixin, UnreadableFileContractMixin
import bypassed_constructor_check  # noqa: E402


class TheCheckerFindsBypassedConstructors(
    TreeCheckContractMixin, UnreadableFileContractMixin, ListedCheckContractMixin, unittest.TestCase
):
    check_module = bypassed_constructor_check
    default_path = "tests/vm/test_t.py"
    unreadable_samples = (b"object.__new__(:\n",)
    unreadable_kwargs = {"listed": {}}
    listed_two_sites_source = """
        a = object.__new__(service.Service)
        b = servers.Provisioner.__new__(servers.Provisioner)
        """
    listed_two_sites_lines = "2, 3"
    listed_two_unlisted_expected = [
        "tests/vm/test_t.py:2: a = object.__new__(service.Service)",
        "tests/vm/test_t.py:3: b = servers.Provisioner.__new__(servers.Provisioner)",
    ]
    listed_clean_source = b"x = 1\n"
    listed_count_label = "bypassed constructors"
    listed_self_path = "scripts/bypassed_constructor_check.py"
    listed_other_path = "tests/vm/test_a.py"
    listed_gone_message = "remove the entries of files that are gone from LISTED (scripts/bypassed_constructor_check.py)"
    repo_failure_message = (
        "build a product object with its own constructor, and lower its file's count in "
        "LISTED when a site goes (scripts/bypassed_constructor_check.py)"
    )

    def test_a_product_class_made_with_new_is_a_site(self):
        self.assertEqual(self.sites("""
            import scheduler_hosts
            def source_fleet(self):
                fleet = scheduler_hosts.FleetHosts.__new__(scheduler_hosts.FleetHosts)
                fleet.machine_attempts = {}
                return fleet
            """), ["fleet = scheduler_hosts.FleetHosts.__new__(scheduler_hosts.FleetHosts)"])
        # object.__new__, an imported or aliased name and a subscript reach a product class too.
        self.assertEqual(self.sites("""
            from vm_acceptance.guest import Guest
            from fixtures import GuestDisplayConfigurationFixtures as Fixtures
            Service = service.Service
            a = object.__new__(Guest)
            b = Fixtures.__new__(Fixtures)
            c = object.__new__(Service)
            d = object.__new__(namespace["Fixture"])
            """), ["a = object.__new__(Guest)", "b = Fixtures.__new__(Fixtures)", "c = object.__new__(Service)",
                   'd = object.__new__(namespace["Fixture"])'])

    def test_a_class_of_the_test_file_is_its_own(self):
        self.assertEqual(self.sites("""
            class Probe:
                pass
            class Recorded(Probe):
                def __new__(cls, text):
                    made = super().__new__(cls)
                    other = cls.__new__(cls)
                    return made
            a = Probe.__new__(Probe)
            b = object.__new__(Recorded)
            """), [])

    def test_a_local_subclass_of_a_product_class_still_skips_its_constructor(self):
        self.assertEqual(self.sites("""
            class Stub(service.Service):
                pass
            class Deeper(Stub):
                pass
            a = object.__new__(Stub)
            b = Deeper.__new__(Deeper)
            """), ["a = object.__new__(Stub)", "b = Deeper.__new__(Deeper)"])

    def test_only_python_test_code_is_read(self):
        source = b"a = object.__new__(service.Service)\n"
        found = bypassed_constructor_check.tree_findings({"tests/vm/test_a.py": source, "scripts/gate.py": source,
                                                          "tests/vm/vm_acceptance/guest.py": source}, {})
        self.assertEqual([path for path, _finding, _rule in found], ["tests/vm/test_a.py"])


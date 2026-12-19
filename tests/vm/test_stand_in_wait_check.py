"""Tests scripts/stand_in_wait_check.py (enforced by make tree-check): waiting on a stand-in method
hangs if already called or never needed, so sites beyond a file's listed count require a reason
comment.
"""

from __future__ import annotations

import textwrap
import unittest

from tree_check_test_support import ListedCheckContractMixin, TreeCheckContractMixin, UnreadableFileContractMixin
import stand_in_wait_check  # noqa: E402


# RuntimeTests.cleanup_pass as it stood still: it waited for a closure check of an allocation of the group, and a
# group a waiting gate had renewed lists none.
CLEANUP_PASS = """
    async def cleanup_pass(self, entity):
        loop = asyncio.get_running_loop()
        done = loop.create_future()
        groups, check = self.subject._producer_cleanup_groups, self.subject._producer_cleanup_eligibility
        def selected():
            return groups()
        def checked(allocation_id, group):
            result = check(allocation_id, group)
            if group == entity:
                loop.call_soon_threadsafe(lambda: done.done() or done.set_result(result))
            return result
        self.subject._producer_cleanup_groups, self.subject._producer_cleanup_eligibility = selected, checked
        try:
            await self.settled(done)
        finally:
            self.subject._producer_cleanup_groups, self.subject._producer_cleanup_eligibility = groups, check
    """


class TheCheckerFindsStandInWaits(
    TreeCheckContractMixin, UnreadableFileContractMixin, ListedCheckContractMixin, unittest.TestCase
):
    check_module = stand_in_wait_check
    default_path = "tests/vm/test_t.py"
    unreadable_samples = (b"self.subject.a = (:\n",)
    unreadable_kwargs = {"listed": {}}
    listed_two_sites_source = """
        def resolve():
            done.set_result(None)
        self.subject.a = resolve
        self.subject.b = resolve
        """
    listed_two_sites_lines = "4, 5"
    listed_two_unlisted_expected = [
        "tests/vm/test_t.py:4: self.subject.a = resolve",
        "tests/vm/test_t.py:5: self.subject.b = resolve",
    ]
    listed_clean_source = b"x = 1\n"
    listed_count_label = "unmarked stand-in waits"
    listed_self_path = "scripts/stand_in_wait_check.py"
    listed_other_path = "tests/vm/test_a.py"
    listed_gone_message = "remove the entries of files that are gone from LISTED (scripts/stand_in_wait_check.py)"
    repo_failure_message = (
        "wait for the state with until(), or say why the call must come with "
        "`# stand-in wait: <reason>`, and lower its file's count in LISTED when a site goes "
        "(scripts/stand_in_wait_check.py)"
    )

    def test_a_stand_in_that_resolves_what_the_test_awaits_is_a_site(self):
        self.assertEqual(self.sites(CLEANUP_PASS), [
            "self.subject._producer_cleanup_groups, self.subject._producer_cleanup_eligibility = selected, checked"])

    def test_every_way_of_putting_one_in_place_and_of_resolving_a_waiter_counts(self):
        self.assertEqual(self.sites("""
            async def test(self, subject):
                entered = asyncio.Event()
                def prepare(machine, assignment):
                    entered.set()
                def tick():
                    loop.call_soon_threadsafe(entered.set)
                def refused(*arguments):
                    future.set_exception(LookupError())
                subject.prepare_assignment = prepare
                setattr(self.subject, "reconcile_active", tick)
                self.subject.controller.settle = lambda *arguments: done.set_result(arguments)
                with mock.patch.object(self.subject, "_alternate_inputs", refused):
                    pass
                with mock.patch.object(subject.attachments, "_absent", new=prepare):
                    pass
                with patch.object(self.subject, "dispatch_once", side_effect=tick):
                    pass
            """), ["subject.prepare_assignment = prepare", 'setattr(self.subject, "reconcile_active", tick)',
                   "self.subject.controller.settle = lambda *arguments: done.set_result(arguments)",
                   'with mock.patch.object(self.subject, "_alternate_inputs", refused):',
                   'with mock.patch.object(subject.attachments, "_absent", new=prepare):',
                   'with patch.object(self.subject, "dispatch_once", side_effect=tick):'])

    def test_a_stand_in_that_resolves_nothing_or_one_on_another_object_is_no_site(self):
        self.assertEqual(self.sites("""
            async def test(self):
                heard = []
                def counted():
                    heard.append("pass")
                def preparing(registration):
                    held.entered.set()
                self.subject._schedule_pass = counted
                self.subject.startup_ready = lambda: False
                self.subject.collector = SimpleNamespace(pass_began=lambda: heard.append("began"))
                self.sources.graph = preparing
                self.subject = Runtime(history)
                self.subject._notify = original
                registry.set(value)
                with mock.patch.object(self.history, "get", side_effect=preparing):
                    pass
            """), [])

    def test_the_nearest_definition_of_the_name_decides(self):
        self.assertEqual(self.sites("""
            def observed():
                return None
            async def test(self):
                def observed():
                    done.set_result(None)
                self.subject._producer_allocations = observed
            async def other(self):
                self.subject._producer_allocations = observed
            """), ["self.subject._producer_allocations = observed"])

    def test_a_reason_on_the_statement_or_directly_above_it_marks_it(self):
        self.assertEqual(self.sites("""
            async def test(self):
                def checked():
                    done.set_result(None)
                # stand-in wait: the test's own cancel below makes this call
                self.subject._producer_cleanup_eligibility = checked
                self.subject._producer_allocations = checked  # stand-in wait: the cancel makes it too
                with mock.patch.object(self.subject, "_record_failure",
                                       checked):  # stand-in wait: the failing call below records it
                    pass
                # stand-in wait:
                self.subject._observe_record = checked
                # stand-in wait: a reason that a blank line separates from the statement

                self.subject.trigger = checked
            """), ["self.subject._observe_record = checked", "self.subject.trigger = checked"])

    def test_only_python_test_code_is_read(self):
        source = textwrap.dedent(CLEANUP_PASS).encode()
        found = stand_in_wait_check.tree_findings({"tests/vm/test_a.py": source, "scripts/gate.py": source}, {})
        self.assertEqual([path for path, _finding, _rule in found], ["tests/vm/test_a.py"])


if __name__ == "__main__":
    unittest.main()

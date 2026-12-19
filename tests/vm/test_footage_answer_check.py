"""Tests scripts/footage_answer_check.py (run in make tree-check), which prevents timing races by
forbidding telling apps the time without awaiting their settled answer in the same function unless
explicitly justified.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin
import footage_answer_check  # noqa: E402
from footage_answer_check import MARKER  # noqa: E402


class TheCheckerFindsUnansweredTimes(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = footage_answer_check
    default_path = "src/compositor/footage/player.rs"
    scanned_cases = [(["src/a.rs", "third-party/x/b.rs", "crates/x/third-party/c.rs", "d.py"], ["src/a.rs"])]

    def test_a_time_told_with_no_answer_awaited_is_refused(self):
        # The player's advance_to as it was: the hand typed right after it.
        self.assertEqual(self.found("""
            impl Player {
                fn advance_to(&mut self, at: Duration) {
                    let now = self.session.clock().elapsed() - self.origin;
                    if at > now {
                        self.session.advance(at - now);
                        self.footage.tell_the_time();
                    }
                }
            }
            """), ["self.footage.tell_the_time();"])

    def test_a_time_whose_answer_is_awaited_in_the_same_function_is_accepted(self):
        self.assertEqual(self.found("""
            impl Player {
                fn fence(&mut self) -> Result<()> {
                    for _ in 0..32 {
                        self.footage.tell_the_time();
                        let footage = self.footage.clone();
                        self.session.wait_for("the answer", |_| footage.settled());
                    }
                    Ok(())
                }
            }
            """), [])

    def test_an_answer_awaited_only_before_the_time_or_in_another_function_does_not_count(self):
        self.assertEqual(self.found("""
            fn first(footage: &FootageClock, session: &mut Session) {
                session.wait_for("the answer", |_| footage.settled());
                footage.tell_the_time();
            }
            fn second(footage: &FootageClock, session: &mut Session) {
                session.wait_for("the answer", |_| footage.settled());
            }
            """), ["footage.tell_the_time();"])

    def test_a_written_reason_exempts_the_call_and_a_bare_marker_does_not(self):
        self.assertEqual(self.found(f"""
            fn reasoned(footage: &FootageClock) {{
                // {MARKER} the session ends right after; nothing acts again
                footage.tell_the_time();
            }}
            fn bare(footage: &FootageClock) {{
                footage.tell_the_time(); // {MARKER}
            }}
            """), ["footage.tell_the_time();"])

    def test_the_definition_comments_and_literals_are_not_calls(self):
        self.assertEqual(self.found("""
            impl FootageClock {
                /// Unlike `.tell_the_time()` elsewhere, this one is documented.
                pub(super) fn tell_the_time(&self) {
                    let text = "footage.tell_the_time()";
                }
            }
            """), [])

if __name__ == "__main__":
    unittest.main()

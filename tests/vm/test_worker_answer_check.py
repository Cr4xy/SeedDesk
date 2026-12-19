"""Tests scripts/worker_answer_check.py (run in every gate via make tree-check) and holds the repo
to it: broker workers answer asynchronously and HeadlessSession::settle drains them, so tests must
not wait on worker bookkeeping directly or register launch completions past hold_launch_completion.
"""

from __future__ import annotations

import textwrap
import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin
import worker_answer_check  # noqa: E402
from worker_answer_check import HARNESS, findings, settle, tree_findings  # noqa: E402

TEST_FILE = "src/compositor/headless/registry_images.rs"


def _found(source: str, path: str = TEST_FILE, test_files: frozenset = frozenset({TEST_FILE, HARNESS})) -> list[str]:
    return [finding.split(": ", 1)[1] for finding, _rule in
            findings(path, textwrap.dedent(source).encode(), test_files=test_files)]


class TheCheckerFindsOptInWaits(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = worker_answer_check
    scanned_cases = [(
        ["src/compositor.rs", "src/compositor/headless/mod.rs", "src/main.rs",
         "src/compositor/headless/printing_services.py", "crates/x/src/compositor/a.rs"],
        ["src/compositor.rs", "src/compositor/headless/mod.rs"],
    )]

    def test_sleep_publication_and_dependent_input_need_an_ordering_event(self):
        # The original fixture (including the intervening comment).
        old = """
            session.services().prepare_for_sleep(true);
            // A key for the program is an exchange with the stopped generation.
            session.tap(keys::W);
        """
        def check(body):
            return _found("fn scenario() {\n" + body + "\n}")

        self.assertEqual(check(old), ["session.tap(keys::W);"])
        self.assertEqual(check(old.replace("// A key", "session.settle(); // A key")),
                         ["session.tap(keys::W);"])
        observed = 'session.wait_for("protected", |s| s.power().preparing);'
        self.assertEqual(check(old.replace("// A key", observed + " // A key")), [])
        self.assertEqual(check(old.replace("// A key", observed.replace("preparing", "can_lock")
                                           + " // A key")), ["session.tap(keys::W);"])

    def test_the_harness_waits_settle_replaced_are_refused(self):
        # The opt-in waits as they stood: the harness's own and a test file's private copy.
        self.assertEqual(_found("""
            impl HeadlessSession {
                pub(super) fn await_launch_preparations(&mut self) {
                    self.wait_for("owned launch preparation", |session| {
                        session.runtime.registry_images_ready_for_change()
                    });
                }
                pub(super) fn wait_for_picture_encoding(&mut self) {
                    self.wait_for("the copied picture to finish encoding", |session| {
                        !session.runtime.capture_encoder.occupied()
                    });
                }
            }
            fn finish_workers(session: &mut HeadlessSession) {
                session.wait_for("registry image worker completion", |session| {
                    session.runtime.registry_images_ready_for_change()
                });
            }
            """, path=HARNESS), [
            'self.wait_for("owned launch preparation", |session| {',
            'self.wait_for("the copied picture to finish encoding", |session| {',
            'session.wait_for("registry image worker completion", |session| {',
        ])

    def test_loops_that_wait_on_the_bookkeeping_are_refused(self):
        self.assertEqual(_found("""
            fn drained(session: &mut HeadlessSession) {
                while !session.runtime.pending_launch_completions.is_empty() {
                    session.turn(Some(Duration::from_millis(10)));
                }
                loop {
                    session.settle();
                    if !session.runtime.registry_image_lifecycle.active {
                        break;
                    }
                }
                for _ in 0..64 {
                    session.settle();
                    if session.worker_answers_owed() {
                        continue;
                    }
                    return;
                }
            }
            """), [
            "while !session.runtime.pending_launch_completions.is_empty() {",
            "loop {",
            "for _ in 0..64 {",
        ])

    def test_a_completion_registered_past_the_harness_is_refused(self):
        self.assertEqual(_found("""
            fn held(session: &mut HeadlessSession) {
                let (sender, _) = session
                    .runtime
                    .register_launch_completion::<()>(None, |_, _| {})
                    .unwrap();
                let (other, _) = session.runtime.register_launch_completion(None, move |_, ()| {}).unwrap();
            }
            """), [
            ".register_launch_completion::<()>(None, |_, _| {})",
            "let (other, _) = session.runtime.register_launch_completion(None, move |_, ()| {}).unwrap();",
        ])

    def test_the_two_owners_are_the_harness_functions_and_only_in_the_harness(self):
        owners = """
            impl HeadlessSession {
                pub(super) fn hold_launch_completion<T: Send + 'static>(&mut self) -> Result<()> {
                    let (sender, token) = self.runtime.register_launch_completion(registry, complete)?;
                    self.held_launch_completions.push(token);
                    Ok(())
                }
                pub(super) fn settle(&mut self) {
                    for _ in 0..64 {
                        if self.worker_answers_owed() {
                            while self.worker_answers_owed() {
                                self.turn(Some(Duration::from_millis(50)));
                            }
                        }
                        return;
                    }
                }
            }
            """
        self.assertEqual(_found(owners, path=HARNESS), [])
        # The same functions anywhere else own nothing.
        self.assertEqual(_found(owners), [
            "let (sender, token) = self.runtime.register_launch_completion(registry, complete)?;",
            "for _ in 0..64 {",
            "while self.worker_answers_owed() {",
        ])
        # A wait elsewhere in the harness is a wait like any other.
        self.assertEqual(_found("""
            impl HeadlessSession {
                pub(super) fn wait_for_workers(&mut self) {
                    self.wait_for("workers", |session| !session.worker_answers_owed());
                }
            }
            """, path=HARNESS), ['self.wait_for("workers", |session| !session.worker_answers_owed());'])

    def test_reads_that_are_not_waits_are_accepted(self):
        self.assertEqual(_found("""
            fn pending(session: &mut HeadlessSession) {
                assert!(!session.runtime.registry_images_ready_for_change());
                assert_eq!(session.runtime.pending_launch_completions.len(), 1);
                session.runtime.pending_launch_completions.retain(|pending| *pending != token);
                session.wait_for("a launch", |session| session.launches().len() > 1);
                for launch in session.launches() {
                    assert!(launch.started().is_some());
                }
            }
            impl Drop for Held {
                fn drop(&mut self) {
                    if self.session.runtime.pending_launch_completions.is_empty() {
                        return;
                    }
                }
            }
            """), [])

    def test_product_code_is_not_read_and_its_test_blocks_are(self):
        product = "src/compositor/applications/lifecycle.rs"
        self.assertEqual(_found("""
            impl Runtime {
                pub(super) fn register_launch_completion<T: Send + 'static>(&mut self) {}
                fn launch(&mut self) {
                    let (started, source) = self.register_launch_completion(None, |_, _: ()| {})?;
                    while !self.registry_images_ready_for_change() {
                        self.turn();
                    }
                    #[cfg(test)]
                    if self.launch_stub.is_some() {
                        let (sender, _) = self.register_launch_completion(None, |_, _: ()| {})?;
                    }
                }
            }
            #[cfg(test)]
            mod tests {
                fn finish(session: &mut Session) {
                    session.wait_for("done", |session| session.runtime.registry_images_ready_for_change());
                }
            }
            """, path=product, test_files=frozenset()), [
            "let (sender, _) = self.register_launch_completion(None, |_, _: ()| {})?;",
            'session.wait_for("done", |session| session.runtime.registry_images_ready_for_change());',
        ])

    def test_forms_shaped_like_waits_are_refused_as_the_docstring_states(self):
        # They wait for nothing, but the rule judges by shape: the bookkeeping is read outside them instead.
        self.assertEqual(_found("""
            fn checked(session: &mut HeadlessSession) {
                session.wait_for("the menu", |session| {
                    assert!(session.runtime.pending_launch_completions.is_empty());
                    session.menu_open()
                });
            }
            fn drained(session: &mut HeadlessSession) {
                while let Some(token) = session.runtime.pending_launch_completions.pop() {
                    session.runtime.loop_handle.remove(token);
                }
            }
            fn counted(session: &HeadlessSession) -> Option<usize> {
                for index in 0..4 {
                    if session.runtime.pending_launch_completions.len() == index {
                        return Some(index);
                    }
                }
                None
            }
            """), [
            'session.wait_for("the menu", |session| {',
            "while let Some(token) = session.runtime.pending_launch_completions.pop() {",
            "for index in 0..4 {",
        ])

    def test_a_for_that_reads_the_bookkeeping_only_in_its_header_is_not_refused(self):
        self.assertEqual(_found("""
            fn pending(session: &HeadlessSession, wanted: RegistrationToken) -> bool {
                for token in session.runtime.pending_launch_completions.iter() {
                    if *token == wanted {
                        return true;
                    }
                }
                false
            }
            """), [])

    def test_comments_and_literals_are_neither_waits_nor_calls(self):
        self.assertEqual(_found("""
            /// Unlike `wait_for(|s| s.runtime.registry_images_ready_for_change())`, settle waits.
            fn described(session: &mut HeadlessSession) {
                let text = "session.runtime.register_launch_completion(None, f)";
                // while session.runtime.pending_launch_completions.is_empty() { turn() }
                session.settle();
            }
            """), [])


class TheTestCodeIsWhatCfgTestDeclares(unittest.TestCase):
    def test_modules_declared_under_cfg_test_and_their_modules_are_test_files(self):
        contents = {
            "src/compositor.rs": textwrap.dedent("""
                #[cfg(test)]
                #[path = "compositor/headless/mod.rs"]
                mod headless;
                #[path = "compositor/applications/lifecycle.rs"]
                mod lifecycle;
                #[cfg(test)]
                #[path = "compositor/tests/generation.rs"]
                mod generation_tests;
                """).encode(),
            "src/compositor/headless/mod.rs": b"mod launches;\npub(super) mod x_server;\n",
            "src/compositor/headless/launches.rs": b"",
            "src/compositor/headless/x_server.rs": b"",
            "src/compositor/applications/lifecycle.rs": textwrap.dedent("""
                mod helpers;
                #[cfg(test)]
                #[path = "lifecycle_tests.rs"]
                mod tests;
                """).encode(),
            "src/compositor/applications/lifecycle/helpers.rs": b"",
            "src/compositor/applications/lifecycle_tests.rs": b"",
            "src/compositor/tests/generation.rs": b"",
        }
        self.assertEqual(sorted(settle(contents)["test_files"]), [
            "src/compositor/applications/lifecycle_tests.rs",
            "src/compositor/headless/launches.rs",
            "src/compositor/headless/mod.rs",
            "src/compositor/headless/x_server.rs",
            "src/compositor/tests/generation.rs",
        ])

    def test_a_tree_reads_its_test_files_whole(self):
        wait = b'fn f(s: &mut S) { s.wait_for("x", |s| s.runtime.registry_images_ready_for_change()); }\n'
        contents = {
            "src/compositor.rs": b"#[cfg(test)]\n#[path = \"compositor/headless/mod.rs\"]\nmod headless;\n",
            "src/compositor/headless/mod.rs": b"mod waits;\n",
            "src/compositor/headless/waits.rs": wait,
            "src/compositor/services/control.rs": wait,
        }
        self.assertEqual([path for path, _finding, _rule in tree_findings(contents)],
                         ["src/compositor/headless/waits.rs"])

if __name__ == "__main__":
    unittest.main()

#!/usr/bin/env python3
"""Local Git fixtures for the official source scanner and scripted integration."""

from __future__ import annotations

from contextlib import ExitStack, redirect_stdout
import io
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
for directory in (str(ROOT / "scripts"), str(Path(__file__).resolve().parent)):
    if directory not in sys.path:
        sys.path.insert(0, directory)
import official_updates as updates  # noqa: E402
import official_upgrade_turn as upgrade  # noqa: E402
import rust_toolchain  # noqa: E402
from repo_test_support import (  # noqa: E402
    git as run_git, read_json, temp_dir, write_file, write_json,
)
from scripted_turn_support import Log, TurnFailure  # noqa: E402


class OfficialUpdates(unittest.TestCase):
    def setUp(self):
        self.directory = temp_dir(self)
        self.public = self.directory / "official"
        self.fork = self.directory / "fork"
        self.report = self.directory / "state" / "official.json"
        self.public.mkdir()
        self.git(self.public, "init", "--initial-branch=published")
        self.configure(self.public)
        self.commit(self.public, "desktop", "original\n", "The public release")
        self.git(self.directory, "clone", str(self.public), str(self.fork))
        self.configure(self.fork)
        # The user's origin has no relation to the official source selector.
        self.git(self.fork, "remote", "set-url", "origin", str(self.directory / "users-fork"))
        self.upstream = patch.object(updates, "UPSTREAM", str(self.public))
        self.upstream.start()
        self.addCleanup(self.upstream.stop)
        # This computer's own KVM and packages are not the fixture's subject.
        self.machine = patch.object(updates, "machine_refusal", return_value=None)
        self.machine.start()
        self.addCleanup(self.machine.stop)
        self.stdout = io.StringIO()
        self.enterContext(redirect_stdout(self.stdout))

    def git(self, root, *args):
        return run_git(root, *args, binary="/usr/bin/git")

    def head(self, root=None):
        return self.git(self.fork if root is None else root, "rev-parse", "HEAD")

    def configure(self, root):
        self.git(root, "config", "user.name", "Test")
        self.git(root, "config", "user.email", "test@example.invalid")
        self.git(root, "config", "commit.gpgSign", "false")

    def commit(self, root, filename, content, message):
        write_file(root / filename, content)
        self.git(root, "add", filename)
        self.git(root, "commit", "-m", message)
        return self.head(root)

    def scan(self, now=100_000, force=False):
        return updates.scan(self.fork, self.report, now=now, force=force)

    def reset_stdout(self):
        self.stdout.seek(0)
        self.stdout.truncate(0)

    def run_upgrade(self, target, log_name, *, on_make=None, extra_patches=()):
        calls = []
        real_run = upgrade.run

        def run(log, step, command, **kwargs):
            if command[0] == "make":
                if on_make is not None:
                    on_make(command)
                calls.append(command)
            else:
                real_run(log, step, command, **kwargs)

        log = Log(self.directory / log_name)
        self.addCleanup(log.close)
        progress = {"commits": [], "applied_summary": ""}
        with ExitStack() as stack:
            stack.enter_context(patch.object(upgrade, "run", side_effect=run))
            gate = stack.enter_context(patch.object(upgrade, "run_the_gate"))
            for item in extra_patches:
                stack.enter_context(item)
            result = upgrade.perform(log, self.fork, target, progress)
        return result, calls, gate, log, progress

    def assert_fast_forwarded(self, target, status, installed, replaced, *, check_clean=True):
        self.assertEqual(status, 0)
        self.assertEqual(self.head(), target)
        if check_clean:
            self.assertEqual(self.git(self.fork, "status", "--porcelain"), "")
        self.assertEqual(installed, [(["./scripts/cargo.sh", "install-toolchain"], self.fork.resolve())])
        self.assertEqual(replaced, [["make", "--no-print-directory", "-C", str(self.fork.resolve()), "run-fast"]])

    def intercept_command(self, target_obj, attribute, keyword, handler):
        real = getattr(target_obj, attribute)

        def wrapped(command, *args, **kwargs):
            if keyword in command:
                return handler(real, command, args, kwargs)
            return real(command, *args, **kwargs)

        return patch.object(target_obj, attribute, side_effect=wrapped)

    def test_diverged_fork_tracks_official_default_branch_without_changing_source_or_origin(self):
        self.commit(self.fork, "customization", "mine\n", "My customization")
        target = self.commit(self.public, "fix", "upstream\n", "Fix the desktop")
        before = self.head()
        origin = self.git(self.fork, "remote", "get-url", "origin")
        document = self.scan()
        self.assertEqual(document["notice"]["key"], target)
        self.assertEqual(document["branch"], "refs/heads/published")
        self.assertEqual(document["count"], 1)
        self.assertIn("Fix the desktop", document["notice"]["opening"])
        self.assertIn("Open Changes to read every incoming change before pressing Send", document["notice"]["opening"])
        self.assertIn("Pressing Send runs the incoming code", document["notice"]["opening"])
        self.assertIn("no model is started", document["notice"]["opening"])
        self.assertNotIn("model takes over", document["notice"]["opening"])
        self.assertIn(
            f"Inspect the complete incoming history with git log HEAD..{target}, "
            f"and everything it changes with git diff HEAD...{target}.",
            document["notice"]["opening"],
        )
        self.assertEqual(document["offer_form"], updates.OFFER_FORM)
        self.assertIn("before anything from them runs", document["notice"]["detail"])
        self.assertEqual(self.head(), before)
        self.assertEqual(self.git(self.fork, "status", "--porcelain"), "")
        self.assertEqual(self.git(self.fork, "remote", "get-url", "origin"), origin)
        self.assertFalse((self.fork / "fix").exists())

    def test_daily_cache_local_integration_and_force_have_independent_meanings(self):
        target = self.commit(self.public, "fix", "one\n", "First update")
        first = self.scan()
        with patch.object(updates, "refresh_remote", side_effect=AssertionError("a cached check must stay local")):
            self.assertEqual(self.scan(now=100_300), first)
            self.git(self.fork, "merge", "--no-edit", target)
            self.assertIsNone(self.scan(now=100_600)["notice"])
        next_target = self.commit(self.public, "another", "two\n", "Second update")
        self.assertEqual(self.scan(now=100_900)["upstream_oid"], target)
        self.assertEqual(self.scan(now=101_000, force=True)["upstream_oid"], next_target)
        self.assertEqual(self.scan(now=101_000)["count"], 1)

    def test_unchanged_inputs_do_not_rewrite_the_report(self):
        self.commit(self.public, "fix", "one\n", "First update")
        self.scan()
        with patch.object(updates.atomic_file, "write_text", side_effect=AssertionError("unchanged report")):
            self.scan(now=100_300)

    def test_custom_commits_alone_are_not_updates_and_no_shared_history_is_explained(self):
        self.commit(self.fork, "customization", "mine\n", "My customization")
        self.assertIsNone(self.scan()["notice"])
        self.git(self.fork, "checkout", "--orphan", "unrelated")
        self.git(self.fork, "rm", "-rf", ".")
        self.commit(self.fork, "other", "unrelated\n", "Unrelated root")
        document = self.scan(now=100_300)
        self.assertIsNone(document["notice"])
        self.assertIn("no shared history", document["comparison_error"])

    def test_network_failure_retains_the_last_success_and_retries_after_an_hour(self):
        self.commit(self.public, "fix", "one\n", "First update")
        first = self.scan()
        with patch.object(updates, "refresh_remote", side_effect=ValueError("offline")) as remote:
            failed = self.scan(now=200_000)
            self.assertEqual(failed["checked_unix"], first["checked_unix"])
            self.assertEqual(failed["notice"], first["notice"])
            self.assertEqual(failed["error"], "offline")
            self.scan(now=200_300)
            self.assertEqual(remote.call_count, 1)
            self.scan(now=203_600)
            self.assertEqual(remote.call_count, 2)
            self.scan(now=203_601, force=True)
            self.assertEqual(remote.call_count, 3)

    def test_an_unavailable_repository_reports_the_git_failure_without_claiming_success(self):
        with patch.object(updates, "UPSTREAM", str(self.directory / "unavailable")):
            document = self.scan()
            self.assertIsNone(document["checked_unix"])
            self.assertIsNone(document["notice"])
            self.assertTrue(document["error"])
            with patch.object(updates, "refresh_remote", side_effect=AssertionError("wait before retrying")):
                self.scan(now=100_300)

    def test_clean_update_keeps_customizations_and_both_parents_then_clears_the_offer(self):
        local = self.commit(self.fork, "customization", "mine\n", "My customization")
        target = self.commit(self.public, "fix", "upstream\n", "Official fix")
        self.scan()
        result, calls, gate, log, progress = self.run_upgrade(target, "update.log")
        self.assertEqual(result["outcome"], "succeeded")
        self.assertEqual(calls, [["make", "fmt"], ["make", "flake-gate"]])
        gate.assert_called_once()
        parents = self.git(self.fork, "rev-list", "--parents", "-n", "1", "HEAD").split()[1:]
        self.assertEqual(parents, [local, target])
        self.assertEqual((self.fork / "customization").read_text(), "mine\n")
        self.assertEqual((self.fork / "fix").read_text(), "upstream\n")
        self.assertIsNone(self.scan(now=100_300)["notice"])
        with patch.object(upgrade, "run", side_effect=AssertionError("already integrated")):
            self.assertTrue(upgrade.perform(log, self.fork, target, progress)["nothing_to_do"])

    def test_conflicts_and_dirty_work_are_retained_and_stop_for_the_person(self):
        local = self.commit(self.fork, "desktop", "my desktop\n", "Custom desktop")
        target = self.commit(self.public, "desktop", "official desktop\n", "Official desktop")
        self.scan()
        log = Log(self.directory / "conflict.log")
        self.addCleanup(log.close)
        with self.assertRaises(TurnFailure) as failure:
            upgrade.perform(log, self.fork, target, {"commits": [], "applied_summary": ""})
        self.assertEqual(failure.exception.step, "merging the official update")
        self.assertEqual(self.head(), local)
        self.assertEqual(self.git(self.fork, "rev-parse", "MERGE_HEAD"), target)
        conflict = (self.fork / "desktop").read_text()
        self.assertIn("my desktop", conflict)
        self.assertIn("official desktop", conflict)
        with self.assertRaisesRegex(ValueError, "uncommitted work"):
            upgrade.perform(log, self.fork, target, {"commits": [], "applied_summary": ""})
        self.assertEqual((self.fork / "desktop").read_text(), conflict)

    def test_a_prepared_target_does_not_move_when_new_official_commits_arrive(self):
        self.commit(self.fork, "custom", "mine\n", "Custom")
        target = self.commit(self.public, "fix", "one\n", "Offered update")
        self.scan()
        newer = self.commit(self.public, "future", "two\n", "Later update")
        self.scan(force=True)
        self.run_upgrade(target, "pinned.log")
        self.assertTrue(updates.is_ancestor(self.fork, target, "HEAD"))
        self.assertFalse(updates.is_ancestor(self.fork, newer, "HEAD"))
        self.assertFalse((self.fork / "future").exists())
        self.assertEqual(self.scan()["count"], 1)

    def test_changed_agent_policy_is_named_before_send_and_does_not_stop_the_merge(self):
        self.commit(self.fork, "customization", "mine\n", "My customization")
        target = self.commit(self.public, "AGENTS.md", "Read this new policy.\n", "Update policy")
        opening = self.scan()["notice"]["opening"]
        self.assertIn("This update changes AGENTS.md", opening)
        self.assertNotIn("changes AGENTS.md, it stops", opening)
        result, _, _, _, _ = self.run_upgrade(target, "policy.log")
        self.assertEqual(result["outcome"], "succeeded")
        self.assertEqual((self.fork / "AGENTS.md").read_text(), "Read this new policy.\n")
        later = self.commit(self.public, "fix", "upstream\n", "Official fix")
        self.assertNotIn("AGENTS.md", self.scan(force=True)["notice"]["opening"])
        self.assertEqual(self.scan()["notice"]["key"], later)

    def test_an_unmodified_checkout_is_offered_make_update_and_merges_nothing_in_a_chat(self):
        target = self.commit(self.public, "fix", "upstream\n", "Official fix")
        notice = self.scan()["notice"]
        self.assertTrue(notice["fast_forward"])
        self.assertIn("make update", notice["detail"])
        self.assertEqual(notice["opening"], "")
        # A chat prepared anyway takes the commit as it is, with no merge commit.
        result, calls, _, _, _ = self.run_upgrade(target, "fast-forward.log")
        self.assertEqual(result["outcome"], "succeeded")
        self.assertEqual(self.head(), target)
        self.assertEqual(calls, [["make", "fmt"], ["make", "flake-gate"]])

    def test_a_tracked_change_keeps_the_chat_route_and_is_noticed_without_a_commit(self):
        self.commit(self.public, "fix", "upstream\n", "Official fix")
        self.assertTrue(self.scan()["notice"]["fast_forward"])
        write_file(self.fork / "desktop", "edited\n")
        notice = self.scan(now=100_300)["notice"]
        self.assertNotIn("fast_forward", notice)
        self.assertTrue(notice["opening"])
        # An untracked file is no change of the checkout's own.
        self.git(self.fork, "checkout", "--", "desktop")
        write_file(self.fork / "notes", "mine\n")
        self.assertTrue(self.scan(now=100_600)["notice"]["fast_forward"])

    def test_a_moved_pin_is_prepared_in_the_chat_before_formatting_and_an_unmoved_one_is_not(self):
        pin = '[toolchain]\nchannel = "{}"\n'
        self.commit(self.public, "rust-toolchain.toml", pin.format("1.100.0"), "Pin Rust 1.100.0")
        self.git(self.fork, "pull", "--ff-only", str(self.public), "published")
        self.commit(self.fork, "customization", "mine\n", "My customization")
        for name, expected in [("same", ["make fmt", "make flake-gate"]),
                               ("moved", ["prepare 1.101.0", "make fmt", "make flake-gate"])]:
            if name == "moved":
                self.commit(self.public, "rust-toolchain.toml", pin.format("1.101.0"), "Move to Rust 1.101.0")
            target = self.commit(self.public, name, "upstream\n", "Official fix")
            self.scan(force=True)
            events = []
            self.run_upgrade(
                target, f"{name}.log",
                on_make=lambda command: events.append(" ".join(command)),
                extra_patches=(patch.object(
                    upgrade.rust_toolchain, "prepare_toolchain",
                    side_effect=lambda pin, release, *_: events.append(f"prepare {release}"),
                ),),
            )
            self.assertEqual(events, expected)

    def apply(self, reply):
        installed, replaced = [], []
        answer = reply if callable(reply) else (lambda prompt: reply)
        status = updates.apply(self.fork, self.report, answer=answer,
                               run_command=lambda command, **kwargs: installed.append((command, kwargs["cwd"])),
                               replace_process=lambda program, arguments: replaced.append(arguments))
        return status, installed, replaced

    def test_make_update_fast_forwards_installs_the_pin_then_runs_make_run_fast_without_a_chat(self):
        before = self.head()
        target = self.commit(self.public, "fix", "upstream\n", "Official fix")
        order = []
        with patch.object(updates, "scan", wraps=updates.scan) as scan:
            status, installed, replaced = self.apply(lambda prompt: order.append(self.head()) or "y")
        self.assertEqual(order, [before], "it asked before anything moved")
        self.assert_fast_forwarded(target, status, installed, replaced)
        self.assertEqual(self.git(self.fork, "rev-list", "--count", "HEAD"), "2", "no merge commit")
        self.assertTrue(scan.call_args_list[0].kwargs["force"], "the incoming commits were checked first")
        self.assertIsNone(read_json(self.report)["notice"], "the Warnings row clears")

    def test_make_update_takes_a_large_update_whose_stat_output_exceeds_probe_bound(self):
        blob = subprocess.run(
            ["/usr/bin/git", "-C", str(self.public), "hash-object", "-w", "--stdin"],
            input="content\n", check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        ).stdout.strip()
        prefix = "large/" + "segment-" * 11
        entries = "".join(f"100644 {blob}\t{prefix}{index:04d}.txt\n" for index in range(1000))
        subprocess.run(
            ["/usr/bin/git", "-C", str(self.public), "update-index", "--index-info"],
            input=entries, check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        self.git(self.public, "commit", "-m", "Large official update")
        target = self.head(self.public)
        stat_output = self.git(self.public, "diff", "--stat", "HEAD~1", "HEAD")
        self.assertGreater(len(stat_output.encode("utf-8")), 64 * 1024)

        status, installed, replaced = self.apply("y")
        self.assert_fast_forwarded(target, status, installed, replaced)

    def test_make_update_still_builds_when_post_move_report_refresh_raises(self):
        for failure in (OSError("disk full"), ValueError("broken report")):
            target = self.commit(self.public, f"fix-{type(failure).__name__}", "upstream\n", "Official fix")
            real_scan = updates.scan
            calls = 0

            def flaky_refresh(*args, **kwargs):
                nonlocal calls
                calls += 1
                if calls == 2:
                    raise failure
                return real_scan(*args, **kwargs)

            self.reset_stdout()
            with patch.object(updates, "scan", side_effect=flaky_refresh):
                status, installed, replaced = self.apply("y")
            self.assert_fast_forwarded(target, status, installed, replaced, check_clean=False)
            self.assertIn(
                f"The update report could not be refreshed, which the update does not need: {failure}",
                self.stdout.getvalue(),
            )

    def test_make_update_judges_arrival_by_head_and_reports_bounded_stderr_on_refusal(self):
        # HEAD reaching the target means success even if Git returned non-zero.
        target = self.commit(self.public, "arrive", "upstream\n", "Arriving update")
        with self.intercept_command(
            updates.subprocess, "run", "merge",
            lambda real, cmd, args, kw: subprocess.CompletedProcess(
                cmd, 1, real(cmd, *args, **kw).stdout, b"post-merge warning\n",
            ),
        ):
            status, installed, replaced = self.apply("y")
        self.assertEqual(status, 0)
        self.assertEqual(self.head(), target)
        self.assertEqual(len(installed), 1)
        self.assertEqual(len(replaced), 1)

        # When HEAD did not arrive, refuse with at most 2 KiB of stderr's end.
        second = self.commit(self.public, "blocked", "upstream\n", "Blocked update")
        big_stderr = ("early-noise-" * 300 + "final-reason-tail\n").encode("utf-8")
        with self.intercept_command(
            updates.subprocess, "run", "merge",
            lambda _real, cmd, _args, _kw: subprocess.CompletedProcess(cmd, 1, b"", big_stderr),
        ):
            with self.assertRaises(updates.Refusal) as raised:
                self.apply("y")
        message = str(raised.exception)
        self.assertTrue(
            message.startswith("The checkout did not arrive at the official commit. Inspect it with git status.\n"),
            message,
        )
        detail = message.split("\n", 1)[1]
        self.assertIn("final-reason-tail", detail)
        self.assertNotIn("early-noise-" * 200, detail)
        self.assertLessEqual(len(detail.encode("utf-8")), 2048)
        self.assertEqual(self.head(), target)
        self.assertNotEqual(target, second)

    def test_make_update_tells_an_up_to_date_checkout_to_run_make_run_fast(self):
        self.reset_stdout()
        status, installed, replaced = self.apply(AssertionError)
        self.assertEqual(status, 0)
        self.assertEqual((installed, replaced), ([], []))
        self.assertIn(
            "This checkout already has every official SeedDesk commit. If an older SeedDesk is running, run make run-fast.",
            self.stdout.getvalue(),
        )

    def test_a_timed_out_check_fetch_waits_a_day_until_make_update_downloads_in_foreground(self):
        first = self.commit(self.public, "first", "one\n", "First update")
        initial = self.scan(now=100_000)
        self.assertEqual(initial["notice"]["key"], first)
        self.assertEqual(self.git(self.fork, "rev-parse", updates.TRACKING_REF), first)

        second = self.commit(self.public, "second", "two\n", "Second update")
        fetch_probes = 0

        def timeout_fetch(_real, command, _args, _kwargs):
            nonlocal fetch_probes
            fetch_probes += 1
            raise subprocess.TimeoutExpired(command, 60)

        with self.intercept_command(updates, "run_bounded_probe", "fetch", timeout_fetch):
            timed_out = self.scan(now=200_000)
            self.assertEqual(timed_out["checked_unix"], 200_000)
            self.assertIsNone(timed_out["error"])
            self.assertEqual(timed_out["download_timed_out"], updates.DOWNLOAD_TIMED_OUT)
            self.assertEqual(timed_out["comparison_error"], updates.DOWNLOAD_TIMED_OUT)
            self.assertIsNone(timed_out["notice"])
            self.assertEqual(timed_out["count"], 0)
            self.assertEqual(self.git(self.fork, "rev-parse", updates.TRACKING_REF), first)
            self.assertEqual(self.git(self.fork, "for-each-ref", updates.CANDIDATE_REF), "")
            self.assertEqual(fetch_probes, 1)

            # Neither an hourly retry nor a scan just short of a day fetches again.
            self.assertIsNone(self.scan(now=200_000 + updates.RETRY_SECONDS)["notice"])
            self.assertIsNone(self.scan(now=200_000 + updates.REFRESH_SECONDS - 1)["notice"])
            self.assertEqual(fetch_probes, 1)

            again = self.scan(now=200_000 + updates.REFRESH_SECONDS)
            self.assertEqual(fetch_probes, 2)
            self.assertEqual(again["comparison_error"], updates.DOWNLOAD_TIMED_OUT)
            self.assertIsNone(again["notice"])

        # make update downloads outside the bounded helper and clears the stored message.
        foreground_fetches = []

        def forbid_bounded_fetch(_real, _command, _args, _kwargs):
            raise AssertionError("make update must not fetch through the bounded helper")

        def record_foreground_fetch(real, command, args, kwargs):
            foreground_fetches.append((list(command), dict(kwargs)))
            return real(command, *args, **kwargs)

        with self.intercept_command(updates, "run_bounded_probe", "fetch", forbid_bounded_fetch), \
                self.intercept_command(updates.subprocess, "run", "fetch", record_foreground_fetch):
            status, installed, replaced = self.apply("y")

        self.assertEqual(status, 0)
        self.assertEqual(self.head(), second)
        self.assertEqual(self.git(self.fork, "rev-parse", updates.TRACKING_REF), second)
        self.assertEqual(self.git(self.fork, "for-each-ref", updates.CANDIDATE_REF), "")
        self.assertEqual(len(foreground_fetches), 1)
        fetch_command, fetch_kwargs = foreground_fetches[0]
        self.assertEqual(fetch_command[:5], ["/usr/bin/git", "-c", "credential.helper=", "-c", "core.askPass="])
        self.assertIn("http.lowSpeedLimit=1", fetch_command)
        self.assertIn("http.lowSpeedTime=60", fetch_command)
        self.assertEqual(fetch_kwargs["stdin"], subprocess.DEVNULL)
        self.assertNotIn("stdout", fetch_kwargs)
        self.assertNotIn("stderr", fetch_kwargs)
        self.assertNotIn("timeout", fetch_kwargs)
        self.assertEqual(fetch_kwargs["env"]["GIT_TERMINAL_PROMPT"], "0")
        self.assertEqual(fetch_kwargs["env"]["GCM_INTERACTIVE"], "never")
        self.assertEqual(len(installed), 1)
        self.assertEqual(len(replaced), 1)
        saved = read_json(self.report)
        self.assertIsNone(saved.get("download_timed_out"))
        self.assertIsNone(saved.get("comparison_error"))
        self.assertIsNone(saved.get("error"))
        self.assertIsNone(saved.get("notice"))

    def test_first_timed_out_check_fetch_creates_no_ref_under_seeddesk(self):
        self.commit(self.public, "first", "one\n", "First update")

        def timeout_fetch(_real, command, _args, _kwargs):
            raise subprocess.TimeoutExpired(command, 60)

        with self.intercept_command(updates, "run_bounded_probe", "fetch", timeout_fetch):
            document = self.scan(now=100_000)
        self.assertEqual(document["comparison_error"], updates.DOWNLOAD_TIMED_OUT)
        self.assertIsNone(document["notice"])
        self.assertEqual(document["count"], 0)
        self.assertEqual(self.git(self.fork, "for-each-ref", "refs/seeddesk"), "")

    def test_interrupting_or_failing_make_update_download_changes_nothing(self):
        before = self.head()
        self.commit(self.public, "fix", "upstream\n", "Official fix")
        refs_before = self.git(self.fork, "for-each-ref", "refs/seeddesk")

        def interrupt_fetch(_real, _command, _args, _kwargs):
            raise KeyboardInterrupt

        with self.intercept_command(updates.subprocess, "run", "fetch", interrupt_fetch):
            with self.assertRaisesRegex(updates.Refusal, r"Stopped\. Nothing was updated\."):
                self.apply(AssertionError)
        self.assertEqual(self.head(), before)
        self.assertEqual(self.git(self.fork, "for-each-ref", "refs/seeddesk"), refs_before)
        self.assertEqual(self.git(self.fork, "status", "--porcelain"), "")
        self.assertFalse(self.report.exists())

        with self.intercept_command(
            updates.subprocess, "run", "fetch",
            lambda _real, cmd, _args, _kw: subprocess.CompletedProcess(cmd, 128),
        ):
            with self.assertRaisesRegex(updates.Refusal, "Git could not download the update; its own message is above."):
                self.apply(AssertionError)
        self.assertEqual(self.head(), before)
        self.assertEqual(self.git(self.fork, "for-each-ref", "refs/seeddesk"), refs_before)
        self.assertFalse(self.report.exists())

    def test_make_update_shows_bounded_messages_for_newest_ten_commits_and_totals(self):
        local = self.head()
        # Commits 1 and 2 are older than the newest 10, so only their subjects appear.
        for index in range(1, 3):
            self.commit(self.public, f"old-{index}", f"{index}\n", f"Old commit {index}\n\nold-body-{index}")
        for index in range(3, 11):
            self.commit(self.public, f"mid-{index}", f"{index}\n", f"Middle commit {index}\n\nmid-body-{index}")
        long_lines = "\n".join(f"body-line-{index:02d}" for index in range(1, 46))
        forty_five = self.commit(self.public, "long-body", "lines\n", f"Many lines commit\n\n{long_lines}")
        forty_five_short = self.git(self.public, "rev-parse", "--short", forty_five)
        wide_body = "deadbeef12 Fake commit subject\nbell\x07cleaned\n" + ("w" * 200)
        target = self.commit(self.public, "wide-body", "wide\n", f"Wide line commit\n\n{wide_body}")
        target_short = self.git(self.public, "rev-parse", "--short", target)

        self.reset_stdout()
        status, installed, replaced = self.apply("n")
        self.assertEqual(status, 0)
        self.assertEqual((installed, replaced), ([], []))
        shown = self.stdout.getvalue()

        self.assertIn("Old commit 1", shown)
        self.assertIn("Old commit 2", shown)
        self.assertNotIn("old-body-1", shown)
        self.assertNotIn("old-body-2", shown)
        self.assertIn("      mid-body-3", shown)
        self.assertIn("      mid-body-10", shown)
        self.assertIn("      body-line-01", shown)
        self.assertIn("      body-line-40", shown)
        self.assertNotIn("body-line-41", shown)
        self.assertIn(f"      … read it all with git show -s {forty_five_short}", shown)
        self.assertIn("      deadbeef12 Fake commit subject", shown)
        self.assertIn("      bell cleaned", shown)
        self.assertNotIn("\x07", shown)
        self.assertIn("      " + ("w" * 159) + "…", shown)
        self.assertNotIn("w" * 160, shown)
        self.assertIn(f"      … read it all with git show -s {target_short}", shown)
        expected_shortstat = self.git(self.fork, "diff", "--no-renames", "--shortstat", local, target)
        self.assertIn(
            f"Together: {expected_shortstat}. To read every change, answer n and run git diff HEAD...{target}",
            shown,
        )

    def test_raising_offer_form_recomputes_a_stored_offer_without_contacting_remote(self):
        self.commit(self.fork, "customization", "mine\n", "My customization")
        target = self.commit(self.public, "fix", "upstream\n", "Fix the desktop")
        document = self.scan(now=100_000)
        stale = {**document, "offer_form": updates.OFFER_FORM - 1,
                 "notice": {**document["notice"], "opening": "older opening"}}
        write_json(self.report, stale, indent=2)
        with patch.object(updates, "refresh_remote", side_effect=AssertionError("cached scan must stay local")):
            refreshed = self.scan(now=100_300)
        self.assertEqual(refreshed["offer_form"], updates.OFFER_FORM)
        self.assertIn(f"git diff HEAD...{target}", refreshed["notice"]["opening"])

    def test_declining_make_update_leaves_everything_untouched(self):
        before = self.head()
        self.commit(self.public, "fix", "upstream\n", "Official fix")
        for reply in ["", "n", "no", "maybe"]:
            status, installed, replaced = self.apply(reply)
            self.assertEqual(status, 0)
            self.assertEqual((installed, replaced), ([], []))
            self.assertEqual(self.head(), before)
            self.assertEqual(self.git(self.fork, "status", "--porcelain"), "")
            self.assertFalse((self.fork / "fix").exists())

        def closed(prompt):
            raise EOFError

        self.assertEqual(self.apply(closed)[:2], (0, []))
        self.assertEqual(self.head(), before)

    def test_make_update_refuses_own_commits_and_tracked_changes_before_asking(self):
        self.commit(self.public, "fix", "upstream\n", "Official fix")
        write_file(self.fork / "desktop", "edited\n")
        with self.assertRaisesRegex(updates.Refusal, "uncommitted changes to tracked files"):
            self.apply(AssertionError)
        self.git(self.fork, "checkout", "--", "desktop")
        own = self.commit(self.fork, "customization", "mine\n", "My customization")
        with self.assertRaisesRegex(updates.Refusal, "commits of its own.*Warnings"):
            self.apply(AssertionError)
        self.assertEqual(self.head(), own)

    def test_a_computer_that_cannot_run_the_gate_is_told_why_on_the_row(self):
        self.commit(self.fork, "customization", "mine\n", "My customization")
        self.commit(self.public, "fix", "upstream\n", "Official fix")
        reason = "the packages qemu-system-x86 that SeedDesk's Test Jobs need are not installed"
        with patch.object(updates, "machine_refusal", return_value=reason):
            notice = self.scan()["notice"]
        self.assertEqual(notice["refusal"], reason)
        self.assertIn("this computer cannot run: " + reason, notice["detail"])
        # Installing what was missing offers the merge again at the next look.
        notice = self.scan(now=100_300)["notice"]
        self.assertNotIn("refusal", notice)
        self.assertIn("before anything from them runs", notice["detail"])
        # The row holds 240 characters: every reason fits, its repair included.
        self.machine.stop()
        for stderr, named in [("the packages " + "qemu, " * 80 + "that SeedDesk's Test Jobs need are not installed", "sudo make run-fast"),
                              ("this release (ubuntu-26.04) has not been validated. Acceptance runs", "not been validated")]:
            refused = subprocess.CompletedProcess([], 78, "", updates.HOST_UNUSABLE_PREFIX + stderr)
            with patch.object(updates.os, "open", return_value=-1), patch.object(updates.os, "close"), \
                    patch.object(updates.subprocess, "run", return_value=refused):
                detail = updates.refusal_detail(updates.machine_refusal(self.fork))
            self.assertIn(named, detail)
            self.assertLessEqual(len(detail), 240)
        self.machine.start()
        self.machine.stop()
        with patch.object(updates.os, "open", side_effect=FileNotFoundError(2, "No such file or directory")):
            self.assertIn("/dev/kvm cannot be opened", updates.machine_refusal(self.fork))
        self.machine.start()

    def test_the_rust_release_an_update_pins_is_read_from_its_exact_commit(self):
        self.commit(self.public, "rust-toolchain.toml", '[toolchain]\nchannel = "1.101.0"\n', "Move to Rust 1.101.0")
        target = self.commit(self.public, "fix", "upstream\n", "Official fix")
        self.scan()
        self.assertEqual(rust_toolchain.revision_pin(self.fork, target).release, "1.101.0")
        self.assertIsNone(rust_toolchain.revision_pin(self.fork, self.head()))
        prepared = []
        with patch.object(rust_toolchain, "prepare_toolchain", side_effect=lambda pin, release, *_: prepared.append(release)), \
                patch.object(rust_toolchain, "rustup_environment", return_value={}):
            rust_toolchain.install(self.fork, target)
        self.assertEqual(prepared, ["1.101.0"])
        self.assertFalse((self.fork / "rust-toolchain.toml").exists(), "nothing of the update was checked out")

    def test_a_failed_check_stops_for_the_person_without_a_model(self):
        target = self.commit(self.public, "fix", "upstream\n", "Official fix")
        self.scan()
        result = self.directory / "failed-result.json"
        argv = ["official_upgrade_turn.py", "--root", str(self.fork), "--log", str(self.directory / "failed.log"),
                "--result", str(result), "--upstream-commit", target]
        real_run = upgrade.run

        def run(log, step, command, **kwargs):
            if command[0] == "make":
                raise TurnFailure(step, " ".join(command), "a check failed")
            real_run(log, step, command, **kwargs)

        with patch.object(sys, "argv", argv), patch.object(upgrade, "run", side_effect=run):
            self.assertEqual(upgrade.main(), 1)
        document = read_json(result)
        self.assertEqual(document["step"], "formatting the official update")
        self.assertFalse(document["hand_over"])

    def test_a_rewritten_official_history_is_refused_until_it_extends_what_was_seen(self):
        release = self.head(self.public)
        seen = self.commit(self.public, "fix", "one\n", "Offered update")
        self.assertEqual(self.scan()["notice"]["key"], seen)
        self.git(self.public, "reset", "--hard", release)
        replacement = self.commit(self.public, "other", "replaced\n", "Replacement history")
        document = self.scan(now=200_000)
        self.assertIsNone(document["notice"])
        self.assertEqual(document["count"], 0)
        self.assertEqual(document["upstream_oid"], seen)
        self.assertIn("history was rewritten", document["comparison_error"])
        self.assertIn(replacement[:12], document["comparison_error"])
        self.assertEqual(self.git(self.fork, "rev-parse", updates.TRACKING_REF), seen)
        self.assertEqual(self.git(self.fork, "for-each-ref", updates.CANDIDATE_REF), "")
        # Local scans keep the offer withdrawn, even after the fork moves on.
        self.commit(self.fork, "customization", "mine\n", "My customization")
        self.assertIsNone(self.scan(now=200_300)["notice"])
        self.assertIn("rewritten", self.scan(now=300_000, force=True)["comparison_error"])
        self.git(self.public, "reset", "--hard", seen)
        extended = self.commit(self.public, "more", "two\n", "Extends the seen tip")
        document = self.scan(now=300_300, force=True)
        self.assertEqual(document["notice"]["key"], extended)
        self.assertIsNone(document["comparison_error"])
        self.assertIsNone(document["rewritten"])
        self.assertEqual(self.git(self.fork, "rev-parse", updates.TRACKING_REF), extended)

    def test_the_observation_ref_guards_history_even_without_a_report(self):
        release = self.head(self.public)
        seen = self.commit(self.public, "fix", "one\n", "Offered update")
        self.scan()
        self.report.unlink()
        self.git(self.public, "reset", "--hard", release)
        self.commit(self.public, "other", "replaced\n", "Replacement history")
        document = self.scan(now=200_000)
        self.assertIsNone(document["notice"])
        self.assertIn("rewritten", document["comparison_error"])
        self.assertEqual(self.git(self.fork, "rev-parse", updates.TRACKING_REF), seen)


if __name__ == "__main__":
    unittest.main()

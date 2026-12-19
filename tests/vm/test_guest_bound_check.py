"""
Tests scripts/guest_bound_check.py (run in every gate via make tree-check).
Refuses fixed-second wait limits in VM harness/guest tools (login helpers once gave loginctl 20 s,
which busy hosts can hit).
"""

from __future__ import annotations

import ast
import textwrap
import unittest

from tree_check_test_support import ROOT, ScannedPathsContractMixin, TreeCheckContractMixin
import guest_bound_check  # noqa: E402
from guest_bound_check import SETTLE_KINDS, findings  # noqa: E402


class TheCheckerFindsWrittenWaitLimits(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = guest_bound_check
    default_path = "tests/vm/vm_acceptance/example.py"
    scanned_cases = [(
        ["tests/vm/vm_acceptance/guest.py", "tests/vm/vm_acceptance/arch_packages/store.py",
         "scripts/scheduler_transport.py", "tests/vm/test_scheduler_diagnostics.py",
         "tests/vm/fake_codex.py", "tests/vm/audio_fixture_custody.py",
         "tests/vm/snapshot_qemu_fixture.py", "tests/vm/vm_transport.py",
         "tests/vm/portal_client.py", "tests/vm/interactive_input.py",
         "tests/vm/camera_guest_fixture.py", "tests/vm/power_service_fixture.py",
         "tests/vm/power_fixture_test.py"],
        ["tests/vm/vm_acceptance/guest.py",
         "tests/vm/vm_acceptance/arch_packages/store.py", "tests/vm/fake_codex.py",
         "tests/vm/audio_fixture_custody.py", "tests/vm/snapshot_qemu_fixture.py",
         # The guest's public portal client, its touchpad service, its Camera client and its
         # logind and UPower oracle.
         "tests/vm/portal_client.py", "tests/vm/interactive_input.py",
         "tests/vm/camera_guest_fixture.py", "tests/vm/power_service_fixture.py"],
    )]

    def test_a_written_timeout_keyword_is_refused_in_every_spelling(self):
        self.assertEqual(self.found('''
            STOP_SECONDS = 10
            def stop(process, deadline, seconds):
                process.wait(timeout=20)
                process.wait(timeout=STOP_SECONDS)
                subprocess.run(command, timeout=2 * 30)
                subprocess.run(command, timeout=deadline.remaining if deadline else 180)
                subprocess.run(command, timeout=seconds or 60)
                subprocess.run(command, timeout=min(deadline.remaining, 30))
            '''), [
                "process.wait(timeout=20) (wait(...) waits at most 20 written seconds)",
                "process.wait(timeout=STOP_SECONDS) (wait(...) waits at most 10 written seconds)",
                "subprocess.run(command, timeout=2 * 30) (run(...) waits at most 60 written seconds)",
                "subprocess.run(command, timeout=deadline.remaining if deadline else 180) "
                "(run(...) waits at most 180 written seconds)",
                "subprocess.run(command, timeout=seconds or 60) (run(...) waits at most 60 written seconds)",
                "subprocess.run(command, timeout=min(deadline.remaining, 30)) "
                "(run(...) waits at most 30 written seconds)"])

    def test_socket_limits_are_refused(self):
        self.assertEqual(self.found('''
            connection.settimeout(20)
            socket.setdefaulttimeout(5)
            socket.create_connection(("127.0.0.1", 22), 3)
            try:
                # The socket keeps its limit for every later wait on it, whatever this handler decides.
                stream = socket.create_connection(("127.0.0.1", 22), timeout=3)
            except TimeoutError:
                pass
            '''), [
                "connection.settimeout(20) (settimeout(...) waits at most 20 written seconds)",
                "socket.setdefaulttimeout(5) (setdefaulttimeout(...) waits at most 5 written seconds)",
                'socket.create_connection(("127.0.0.1", 22), 3) (create_connection(...) waits at most 3 written seconds)',
                'stream = socket.create_connection(("127.0.0.1", 22), timeout=3) '
                '(create_connection(...) waits at most 3 written seconds)'])

    def test_a_returning_wait_is_refused_only_when_running_out_fails(self):
        self.assertEqual(self.found('''
            def stalled(done, watcher):
                if not done.wait(30):
                    raise TimeoutError("never done")
                if watcher.poll(5000):
                    pass
                else:
                    raise RuntimeError("no event")
                assert done.wait(10)
            def paced(halt, stop, gate):
                while not halt.wait(1.0):
                    sample()
                if not stop.wait(120):
                    record_stall()
                while gate.poll() is None:
                    try:
                        gate.wait(timeout=1.0)
                    except subprocess.TimeoutExpired:
                        pass
            def ladder(process):
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
                try:
                    run_test()
                except BaseException:
                    process.kill()
                    process.wait(timeout=20)
                    raise
                finally:
                    process.wait(timeout=20)
            def unavailable(process):
                try:
                    return process.wait(timeout=120)
                except (OSError, subprocess.TimeoutExpired):
                    return {"available": False}
            def failing(process, selector):
                try:
                    return process.wait(timeout=120)
                except subprocess.TimeoutExpired as error:
                    raise RuntimeError("never ended") from error
                if not selector.select(timeout=60):
                    pass
            '''), [
                'if not done.wait(30): (wait(...) waits at most 30 written seconds)',
                'if watcher.poll(5000): (poll(...) waits at most 5000 written seconds)',
                'assert done.wait(10) (wait(...) waits at most 10 written seconds)',
                'return process.wait(timeout=120) (wait(...) waits at most 120 written seconds)'])

    def test_require_assert_exit_and_fail_fail_in_place_as_raise_does(self):
        # In the VM harness `require(condition, ...)` is the ordinary failure, not a bare `raise`.
        self.assertEqual(self.found('''
            def awaited(done, process):
                require(done.wait(30), "the copy never finished", "finish it", "ls")
                if not done.wait(20):
                    require(False, "the copy never finished", "finish it", "ls")
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    require(False, "the copy never ended", "end it", "ps")
                try:
                    process.wait(timeout=11)
                except subprocess.TimeoutExpired:
                    assert False, "the copy never ended"
                try:
                    process.wait(timeout=12)
                except subprocess.TimeoutExpired:
                    sys.exit("the copy never ended")
                try:
                    process.wait(timeout=13)
                except subprocess.TimeoutExpired:
                    self.fail("the copy never ended")
                try:
                    process.wait(timeout=14)
                except subprocess.TimeoutExpired:
                    os._exit(0)
            '''), [
                'require(done.wait(30), "the copy never finished", "finish it", "ls") '
                '(wait(...) waits at most 30 written seconds)',
                'if not done.wait(20): (wait(...) waits at most 20 written seconds)',
                'process.wait(timeout=10) (wait(...) waits at most 10 written seconds)',
                'process.wait(timeout=11) (wait(...) waits at most 11 written seconds)',
                'process.wait(timeout=12) (wait(...) waits at most 12 written seconds)',
                'process.wait(timeout=13) (wait(...) waits at most 13 written seconds)'])

    def test_a_pace_or_a_ladder_whose_expiry_decides_nothing_is_no_finding(self):
        # A queue's or a download's expiry caught and let go, and a cleanup helper's default used only by its ladder.
        self.assertEqual(self.found('''
            def stop(process, timeout=10):
                process.terminate()
                try:
                    process.wait(timeout=timeout)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
            def drain(items, halt):
                while not halt.is_set():
                    try:
                        items.get(timeout=1)
                    except queue.Empty:
                        continue
                with contextlib.suppress(queue.Empty):
                    items.get(timeout=1)
            def fetch(url):
                try:
                    return urllib.request.urlopen(url, timeout=5).read()
                except urllib.error.URLError:
                    return None
            def judged(process, timeout=10):
                process.wait(timeout=timeout)
            '''), ["def judged(process, timeout=10): (judged(timeout=...) defaults to 10 written seconds)"])

    def test_a_written_default_of_a_timeout_parameter_is_refused(self):
        # As await_portal_client(timeout=150.0) gave every caller that named no bound a fixed limit.
        self.assertEqual(self.found('''
            def await_client(guest, description, timeout: float = 150.0):
                return guest.wait(description, timeout)
            def await_poweroff(self, *, timeout=None, seconds=60):
                return self.process.wait(timeout=event_seconds(60.0 if timeout is None else timeout, "poweroff"))
            '''), ["def await_client(guest, description, timeout: float = 150.0): "
                   "(await_client(timeout=...) defaults to 150 written seconds)"])

    def test_a_written_budget_of_a_bounded_wait_for_an_event_is_refused(self):
        # As 40 frames of the VM harness waited ACTION_OUTCOME_TIMEOUT, or 30, for an outcome a require then judged.
        self.assertEqual(self.found('''
            from .visual_constants import ACTION_OUTCOME_TIMEOUT
            PATIENCE = 10.0
            def marker(guest):
                with bounded_wait(MarginKind.GUEST_PATH, ACTION_OUTCOME_TIMEOUT) as wait:
                    while not wait.expired:
                        if probe(guest):
                            wait.matched = True
                            break
                evidence = guest.ssh("ls")
                require(probe(guest), "no marker", "make one", evidence)
            def live(guest, clock):
                with bounded_wait(MarginKind.WINDOW_STATE, PATIENCE, clock=clock.monotonic) as wait:
                    while not mapped(guest):
                        if wait.expired:
                            return guest.observation
                    wait.matched = True
                    return guest.observation
            def arrow(guest, kind):
                for corner in corners:
                    with bounded_wait(kind=kind, budget=2 * 15) as wait:
                        while not wait.expired:
                            if drawn(corner):
                                return
                raise RuntimeError("no arrow on any corner")
            '''), [
                "with bounded_wait(MarginKind.GUEST_PATH, ACTION_OUTCOME_TIMEOUT) as wait: "
                "(bounded_wait(...) waits at most ACTION_OUTCOME_TIMEOUT written seconds)",
                "with bounded_wait(MarginKind.WINDOW_STATE, PATIENCE, clock=clock.monotonic) as wait: "
                "(bounded_wait(...) waits at most 10 written seconds)",
                "with bounded_wait(kind=kind, budget=2 * 15) as wait: "
                "(bounded_wait(...) waits at most 30 written seconds)"])

    def test_a_bounded_wait_whose_running_out_decides_nothing_keeps_its_number(self):
        # A grace before an escalation, a settle window, a calibration loop, and derived budgets.
        self.assertEqual(self.found('''
            def stop(guest, pids):
                guest.ssh("kill " + pids)
                with bounded_wait(MarginKind.PROCESS_STATE, 5.0) as wait:
                    while not wait.expired:
                        if gone(guest, pids):
                            wait.matched = True
                            return
                guest.ssh("kill -KILL " + pids)
            def retire(guest, session):
                with bounded_wait(MarginKind.SESSION_STATE, 2) as wait:
                    while not wait.expired:
                        if retired(session):
                            return
                guest.ssh("loginctl kill-session " + session)
                with bounded_wait(MarginKind.SESSION_STATE, event_seconds(30, "the session retiring")) as wait:
                    while not wait.expired:
                        if retired(session):
                            return
                require(retired(session), "the session survived", "retire it", "loginctl")
            def quiet(guest):
                with bounded_wait(MarginKind.FRAME_QUIET, 2.0) as wait:
                    while not wait.expired:
                        changed = moved(guest)
                with bounded_wait(MarginKind.JOURNAL_QUIET, 3) as wait:
                    pass
                require(not changed, "the frame moved", "hold it", "open frame.ppm")
            def cost(samples):
                for _ in range(samples):
                    with bounded_wait(MarginKind.CONDITION, 1.0) as observation:
                        observation.matched = True
                return {"samples": samples}
            def derived(guest, deadline, seconds):
                with bounded_wait(MarginKind.GUEST_FILE, deadline.remaining) as wait:
                    pass
                with bounded_wait(MarginKind.GUEST_FILE, seconds) as wait:
                    pass
                with bounded_wait(MarginKind.LOCK_ACQUISITION, dilated(LOCK_SECONDS)) as wait:
                    pass
                require(done(guest), "not done", "finish", "ls")
            '''), [])

    def test_the_settle_windows_are_the_ledger_s_own(self):
        # A settle window keeps its written length; every other kind is a deadline for an event. Read as the
        # ledger's text, as the rule reads the harness, rather than imported with the harness behind it.
        ledger = ast.parse((ROOT / "tests/vm/vm_acceptance/margins.py").read_text(encoding="utf-8"))
        sense = next(node.value for node in ledger.body
                     if isinstance(node, ast.AnnAssign) and getattr(node.target, "id", "") == "MARGIN_BOUNDARY_SENSE")
        settle = {key.attr for key, value in zip(sense.keys, sense.values)
                  if isinstance(value, ast.Attribute) and value.attr == "SETTLE_WINDOW"}
        self.assertEqual(set(SETTLE_KINDS), settle)
        self.assertGreater(len(sense.keys), len(settle), "every other kind bounds a wait for an event")

    def test_an_upper_case_name_is_a_written_number_wherever_it_was_bound(self):
        # As ACTION_OUTCOME_TIMEOUT, imported from visual_constants, reached the waits that ran out on loaded hosts.
        self.assertEqual(self.found('''
            from .configuration import SSH_SECONDS
            DERIVED_SECONDS = dilated(30)
            def run(process, deadline):
                process.wait(timeout=SSH_SECONDS)
                process.wait(timeout=DERIVED_SECONDS)
                subprocess.run(command, timeout=min(SSH_SECONDS, deadline.remaining))
            def await_client(guest, timeout=SSH_SECONDS):
                return guest.wait(timeout)
            '''), [
                "process.wait(timeout=SSH_SECONDS) (wait(...) waits at most SSH_SECONDS written seconds)",
                "subprocess.run(command, timeout=min(SSH_SECONDS, deadline.remaining)) "
                "(run(...) waits at most SSH_SECONDS written seconds)",
                "def await_client(guest, timeout=SSH_SECONDS): "
                "(await_client(timeout=...) defaults to SSH_SECONDS written seconds)"])

    def test_a_branching_journal_or_path_wait_whose_running_out_fails_is_refused(self):
        # A journal or guest-path wait declared to branch keeps its written seconds, so the declaration is read: a
        # require on its answer, in place or after it, or its answer handed to a caller makes it a failing wait.
        self.assertEqual(self.found('''
            from .visual_constants import ACTION_OUTCOME_TIMEOUT
            def judged(guest, journal):
                journal, seen = wait_for_journal(guest, journal, ready, 20.0, branches=True)
                require(seen, "not ready", "start it", "journalctl")
            def in_place(guest):
                require(wait_for_guest_path(guest, path, present=True, seconds=ACTION_OUTCOME_TIMEOUT, branches=True),
                        "no path", "make it", "ls")
                if not guest.wait_for_journal(ready, 15, branches=True):
                    raise RuntimeError("not ready")
            def handed_on(guest, journal):
                return wait_for_journal(guest, journal, ready, seconds=10, branches=True)
            def one_look_in_a_frame(guest, journal, deadline):
                with bounded_wait(MarginKind.JOURNAL, deadline.remaining) as wait:
                    journal, seen = wait_for_journal(guest, journal, ready, 5.0, branches=True)
                require(seen, "not ready", "start it", "journalctl")
            '''), [
                "journal, seen = wait_for_journal(guest, journal, ready, 20.0, branches=True) "
                "(wait_for_journal(...) waits at most 20 written seconds)",
                "require(wait_for_guest_path(guest, path, present=True, seconds=ACTION_OUTCOME_TIMEOUT, branches=True), "
                "(wait_for_guest_path(...) waits at most ACTION_OUTCOME_TIMEOUT written seconds)",
                "if not guest.wait_for_journal(ready, 15, branches=True): "
                "(wait_for_journal(...) waits at most 15 written seconds)",
                "return wait_for_journal(guest, journal, ready, seconds=10, branches=True) "
                "(wait_for_journal(...) waits at most 10 written seconds)",
                "journal, seen = wait_for_journal(guest, journal, ready, 5.0, branches=True) "
                "(wait_for_journal(...) waits at most 5 written seconds)"])

    def test_a_branching_wait_that_answers_a_caller_or_is_called_through_its_module_is_read(self):
        # A miss an `if` returns to a caller is handed on, as a frame's is. A call through the module takes its
        # budget by the function's positions (guest, journal, predicate, seconds), a method call by the method's
        # (predicate, seconds).
        self.assertEqual(self.found('''
            def present(guest, path):
                if not wait_for_guest_path(guest, path, present=True, seconds=5, branches=True):
                    return False
                return True
            def through_the_module(guest, observed):
                observed, seen = journal.wait_for_journal(guest, observed, ready, 5, branches=True)
                require(seen, "not ready", "start it", "journalctl")
            def method(guest):
                seen = guest.wait_for_journal(ready, 7, branches=True)
                require(seen, "not ready", "start it", "journalctl")
            '''), [
                "if not wait_for_guest_path(guest, path, present=True, seconds=5, branches=True): "
                "(wait_for_guest_path(...) waits at most 5 written seconds)",
                "observed, seen = journal.wait_for_journal(guest, observed, ready, 5, branches=True) "
                "(wait_for_journal(...) waits at most 5 written seconds)",
                "seen = guest.wait_for_journal(ready, 7, branches=True) "
                "(wait_for_journal(...) waits at most 7 written seconds)"])

    def test_a_branching_journal_or_path_wait_whose_running_out_decides_nothing_keeps_its_number(self):
        # As a pointer walk's probe, a look whose miss the answer of a later wait judges, and a retried Enter's pace;
        # and the waits that make their written budget generous themselves are not read at all.
        self.assertEqual(self.found('''
            def probe(guest, observed, seconds=5.0):
                observed, answered = wait_for_journal(guest, observed, landed, seconds, branches=True)
                if not answered:
                    return observed, None
                return observed, where(observed)
            def press(guest, journal, follows):
                try:
                    journal, _ = wait_for_journal(guest, journal, pressed, PRESS_SECONDS, branches=follows)
                finally:
                    release(guest)
                if follows:
                    journal, released = wait_for_journal(guest, journal, let_go, PRESS_SECONDS)
                    require(released, "no release", "route it", "journalctl")
                require(pressed(journal), "no press", "route it", "journalctl")
            def submit(guest, journal, seconds):
                with bounded_wait(MarginKind.MUTATOR_STATE, seconds) as wait:
                    while True:
                        press_key(guest, "ret")
                        remaining = wait.remaining
                        journal, accepted = wait_for_journal(guest, journal, admitted, min(2.0, remaining),
                                                             branches=True)
                        if accepted:
                            return journal
                        if remaining <= 0:
                            break
                require(False, "never admitted", "inspect the keyboard", "journalctl")
            def generous(guest, journal):
                journal, seen = wait_for_journal(guest, journal, ready, 20.0)
                require(seen, "not ready", "start it", "journalctl")
                require(wait_for_guest_path(guest, path, present=True, seconds=30.0), "no path", "make it", "ls")
                journal, moved = wait_for_journal(guest, journal, changed, 3, negative=True)
                journal, ok = wait_for_journal(guest, journal, ready, 20.0, branches=False)
                require(ok and not moved, "not ready", "start it", "journalctl")
            '''), [])

    def test_a_lifetime_written_from_a_clock_read_is_refused_where_running_out_fails(self):
        # As the shortcut client's `time.monotonic() + 900`, after which it raised. A pace and a collection window
        # whose running out fails nothing keep their numbers; a derived lifetime is no finding.
        self.assertEqual(self.found('''
            CACHE_SECONDS = 7200
            def serve(control):
                deadline = time.monotonic() + 900
                while time.monotonic() < deadline:
                    if control.exists():
                        return
                raise TimeoutError("not closed within its lifetime")
            def provision(timing):
                deadline = timing.monotonic() + CACHE_SECONDS
                while timing.monotonic() < deadline:
                    look()
                raise RuntimeError("did not finish")
            def check(clock):
                limit = clock.monotonic() + 30
                if clock.monotonic() >= limit:
                    raise RuntimeError("stalled")
            def paced(seconds):
                due = time.monotonic() + 5.0
                if time.monotonic() >= due:
                    click()
                end = time.monotonic() + seconds
                while time.monotonic() < end:
                    look()
                raise TimeoutError("the derived lifetime ran out")
            def collected():
                ends = time.monotonic() + 20
                while time.monotonic() < ends:
                    look()
                record()
            '''), [
                "deadline = time.monotonic() + 900 "
                "(deadline lasts 900 written seconds from a clock read, and running out fails)",
                "deadline = timing.monotonic() + CACHE_SECONDS "
                "(deadline lasts 7200 written seconds from a clock read, and running out fails)",
                "limit = clock.monotonic() + 30 (limit lasts 30 written seconds from a clock read, and running out fails)"])

    def test_a_lifetime_that_ends_a_loop_bounds_a_wait_or_answers_a_caller_is_read_too(self):
        # As the audio fixture's supervisor broke out of its reaping loop and then exited 1, its custody joined a
        # producer for what was left of a written 12 s and then raised, and a look returned False to a caller that
        # judges it. A pace that only looks again keeps its number.
        self.assertEqual(self.found('''
            def broken(children, errors):
                expires = time.monotonic() + 5
                while True:
                    if not children():
                        break
                    if time.monotonic() >= expires:
                        errors.append("descendants outlived the allowance")
                        break
                if errors:
                    raise SystemExit(1)
            def joined(worker):
                expires = time.monotonic() + 12
                worker.join(max(0, expires - time.monotonic()))
                if worker.is_alive():
                    raise AssertionError("the producer did not retire")
            def returned(ready):
                deadline = time.monotonic() + 30
                while not ready():
                    if time.monotonic() > deadline:
                        return False
                return True
            def paced(stop):
                due = time.monotonic() + 1
                while not stop.wait(max(0, due - time.monotonic())):
                    checkpoint()
            '''), [
                "expires = time.monotonic() + 5 (expires lasts 5 written seconds from a clock read, and running out fails)",
                "expires = time.monotonic() + 12 "
                "(expires lasts 12 written seconds from a clock read, and running out fails)",
                "deadline = time.monotonic() + 30 "
                "(deadline lasts 30 written seconds from a clock read, and running out fails)"])

    def test_what_follows_a_lifetime_judges_it_only_by_failing_as_what_follows_a_frame_does(self):
        # A value returned after a lifetime is what the run saw, not the lifetime's verdict: a pace followed by a
        # return, a collection window that returns what it collected, and a wait whose expiry a handler answers
        # without failing keep their numbers. An expiry branch that returns a value still hands the verdict on.
        self.assertEqual(self.found('''
            def paced(probe, result):
                due = time.monotonic() + 1
                while time.monotonic() < due:
                    probe()
                if result:
                    return result
            def collected(look):
                ends = time.monotonic() + 20
                seen = []
                while time.monotonic() < ends:
                    seen.append(look())
                return seen
            def taken(q):
                end = time.monotonic() + 5
                try:
                    return q.get(timeout=end - time.monotonic())
                except queue.Empty:
                    return None
            def returned(ready):
                deadline = time.monotonic() + 30
                while not ready():
                    if time.monotonic() > deadline:
                        return False
                return True
            '''), [
                "deadline = time.monotonic() + 30 "
                "(deadline lasts 30 written seconds from a clock read, and running out fails)"])

    def test_a_lifetime_s_loop_is_read_as_a_frame_and_a_wait_that_returns_its_expiry_is_never_answered(self):
        # Lifetime loops mirror frame bodies: in-place failure or return judges them, while
        # post-loop returns only judge loops that also exit on the awaited condition.
        # Handlers answer expiry only for raising waits and only if they neither fail nor
        # defer-raise (audio-fixture retirement kept errors and raised at the end).
        self.assertEqual(self.found('''
            def returns_in_the_loop(probe):
                deadline = time.monotonic() + 30
                while time.monotonic() < deadline:
                    if probe():
                        return True
                return False
            def returns_in_its_else(probe):
                deadline = time.monotonic() + 31
                while time.monotonic() < deadline:
                    if probe():
                        return True
                else:
                    return False
            def leaves_the_loop(probe):
                deadline = time.monotonic() + 32
                while True:
                    if probe():
                        return True
                    if time.monotonic() > deadline:
                        break
                return False
            def looks_in_its_test(look):
                end = time.monotonic() + 33
                while time.monotonic() < end and not look():
                    pass
                return look()
            def selects(stream):
                end = time.monotonic() + 34
                ready = select.select([stream], [], [], end - time.monotonic())
                return bool(ready[0])
            def keeps_the_error(command, errors):
                end = time.monotonic() + 35
                try:
                    subprocess.run(command, timeout=end - time.monotonic())
                except subprocess.TimeoutExpired as error:
                    errors.append(error)
                if errors:
                    raise errors[0]
            def framed(look):
                with margins.bounded_wait("x", 36) as wait:
                    while not wait.expired:
                        look()
                return state
            class Custody:
                def retire(self, workers):
                    errors = []
                    expires = time.monotonic() + 12
                    for worker in workers:
                        try:
                            worker.join(max(0, expires - time.monotonic()))
                            if worker.is_alive():
                                raise AssertionError("the audio fixture producer did not retire")
                        except BaseException as error:
                            errors.append(error)
                    if errors:
                        raise errors[0]
            '''), [
                "deadline = time.monotonic() + 30 "
                "(deadline lasts 30 written seconds from a clock read, and running out fails)",
                "deadline = time.monotonic() + 31 "
                "(deadline lasts 31 written seconds from a clock read, and running out fails)",
                "deadline = time.monotonic() + 32 "
                "(deadline lasts 32 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 33 (end lasts 33 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 34 (end lasts 34 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 35 (end lasts 35 written seconds from a clock read, and running out fails)",
                "expires = time.monotonic() + 12 "
                "(expires lasts 12 written seconds from a clock read, and running out fails)"])

    def test_an_expiry_recorded_for_a_later_check_is_judged_by_that_check_as_a_frame_is(self):
        # A handler/suppress answering a lifetime expiry decides nothing in place, but a later
        # failure checking a recorded sentinel (e.g. out = None or flag) judges it.
        # Escalating-only graces and handler returns keep their numbers; written timeout= keywords
        # are intentionally not tracked past their handler (see rule docstring).
        self.assertEqual(self.found('''
            STALL_SECONDS = 43
            def recorded_none(command):
                end = time.monotonic() + 40
                try:
                    out = subprocess.run(command, timeout=end - time.monotonic())
                except subprocess.TimeoutExpired:
                    out = None
                require(out is not None, "the command did not finish")
            def flagged(command):
                end = time.monotonic() + 41
                expired = False
                try:
                    subprocess.run(command, timeout=end - time.monotonic())
                except subprocess.TimeoutExpired:
                    expired = True
                if expired:
                    raise RuntimeError("the command did not finish")
            def suppressed(command):
                end = time.monotonic() + 42
                out = None
                with contextlib.suppress(subprocess.TimeoutExpired):
                    out = subprocess.run(command, timeout=end - time.monotonic())
                require(out is not None, "the command did not finish")
            def escalated(process):
                try:
                    process.communicate(timeout=STALL_SECONDS)
                except subprocess.TimeoutExpired:
                    process.kill()
            def unavailable(q):
                end = time.monotonic() + 44
                try:
                    return q.get(timeout=end - time.monotonic())
                except queue.Empty:
                    return None
            '''), [
                "end = time.monotonic() + 40 (end lasts 40 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 41 (end lasts 41 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 42 (end lasts 42 written seconds from a clock read, and running out fails)"])

    def test_a_lifetime_s_loop_inside_a_frame_s_loop_is_that_frame_s_pace(self):
        # A lifetime loop inside a bounded_wait loop only paces the frame: body returns and
        # post-loop checks belong to the frame.
        # The lifetime loop's own else clause (run on its own expiry) and lifetime loops outside a
        # frame loop still judge the lifetime.
        self.assertEqual(self.found('''
            def paced_in_a_frame(seen, click, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    while not wait.expired:
                        click()
                        due = time.monotonic() + 1
                        while time.monotonic() < due:
                            if seen():
                                return True
                raise RuntimeError("never seen")
            def once_in_a_frame(seen, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget):
                    due = time.monotonic() + 2
                    while time.monotonic() < due:
                        if seen():
                            return True
                raise RuntimeError("never seen")
            def paced_expiry_fails(seen, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    while not wait.expired:
                        due = time.monotonic() + 3
                        while time.monotonic() < due:
                            if seen():
                                return True
                        else:
                            raise RuntimeError("not seen within its pace")
            '''), [
                "due = time.monotonic() + 2 (due lasts 2 written seconds from a clock read, and running out fails)",
                "due = time.monotonic() + 3 (due lasts 3 written seconds from a clock read, and running out fails)"])

    def test_only_the_frame_s_own_poll_that_goes_round_again_is_its_pace(self):
        # A lifetime is the frame's pace only inside a loop polling frame.expired with no
        # return/break after its use before loop end (not in count/item loops or settle windows).
        # Non-failing grace frames holding a 30 s wait per path are still judged by a require after
        # both frames.
        self.assertEqual(self.found('''
            def counted_in_a_frame(seen, click, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    for _ in range(3):
                        click()
                        due = time.monotonic() + 71
                        while time.monotonic() < due:
                            if seen():
                                return True
                raise RuntimeError("never seen")
            def returns_after_its_pace(seen, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    while not wait.expired:
                        due = time.monotonic() + 72
                        while time.monotonic() < due:
                            if seen():
                                return True
                        return False
            def breaks_out_after_its_pace(seen, click, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    while not wait.expired:
                        click()
                        due = time.monotonic() + 73
                        while time.monotonic() < due:
                            if seen():
                                return True
                        break
                raise RuntimeError("never seen")
            def settles_then_returns(look):
                with margins.bounded_wait(MarginKind.FRAME_QUIET, 2) as quiet:
                    while not quiet.expired:
                        due = time.monotonic() + 74
                        while time.monotonic() < due:
                            if look():
                                return True
                        return False
            def waited_in_a_count(done, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    for _ in range(3):
                        end = time.monotonic() + 75
                        ok = done.wait(end - time.monotonic())
                        if ok:
                            break
                require(ok, "never done")
            def every_path_under_a_grace(paths, exists, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, 5) as wait:
                    for path in paths:
                        end = time.monotonic() + 76
                        while time.monotonic() < end and not exists(path):
                            pass
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as later:
                    while not later.expired:
                        pass
                require(all(exists(path) for path in paths), "a path is missing")
            def answered_per_command(commands, budget):
                hung = False
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    for command in commands:
                        end = time.monotonic() + 77
                        try:
                            subprocess.run(command, timeout=end - time.monotonic())
                        except subprocess.TimeoutExpired:
                            hung = True
                if hung:
                    raise RuntimeError("a command hung")
            def paced_in_its_poll(seen, click, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    while not wait.expired:
                        click()
                        due = time.monotonic() + 78
                        while time.monotonic() < due:
                            if seen():
                                return True
                        click()
                raise RuntimeError("never seen")
            '''), [
                "due = time.monotonic() + 71 (due lasts 71 written seconds from a clock read, and running out fails)",
                "due = time.monotonic() + 72 (due lasts 72 written seconds from a clock read, and running out fails)",
                "due = time.monotonic() + 73 (due lasts 73 written seconds from a clock read, and running out fails)",
                "due = time.monotonic() + 74 (due lasts 74 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 75 (end lasts 75 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 76 (end lasts 76 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 77 (end lasts 77 written seconds from a clock read, and running out fails)"])

    def test_the_frame_s_poll_is_a_pace_only_when_its_expiry_alone_ends_it(self):
        # Frame-pace exemption requires a loop test of frame.expired alone on an event-wait frame
        # (settle windows are unread) with no return, break, or failure in the body.
        # Because the body re-runs on each round, checks before the wait still run after expiry;
        # nested count-loop paces and post-poll frame returns still pass.
        self.assertEqual(self.found('''
            def counted_in_its_test(seen, click, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    attempts = 0
                    while not wait.expired and attempts < 3:
                        attempts += 1
                        click()
                        due = time.monotonic() + 101
                        while time.monotonic() < due:
                            if seen():
                                return True
                raise RuntimeError("never seen")
            def counted_at_its_top(seen, click, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    attempts = 0
                    while not wait.expired:
                        if attempts == 3:
                            raise RuntimeError("never seen")
                        attempts += 1
                        click()
                        due = time.monotonic() + 102
                        while time.monotonic() < due:
                            if seen():
                                return True
            def returns_at_its_top(seen, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    missed = False
                    while not wait.expired:
                        if missed:
                            return False
                        due = time.monotonic() + 103
                        while time.monotonic() < due:
                            if seen():
                                return True
                        missed = True
            def breaks_at_its_top(seen, click, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    tried = False
                    while not wait.expired:
                        if tried:
                            break
                        tried = True
                        click()
                        due = time.monotonic() + 104
                        while time.monotonic() < due:
                            if seen():
                                return True
                raise RuntimeError("never seen")
            def settles(look):
                with margins.bounded_wait(MarginKind.FRAME_QUIET, 2) as quiet:
                    while not quiet.expired:
                        due = time.monotonic() + 105
                        while time.monotonic() < due:
                            if look():
                                return True
                raise RuntimeError("never seen")
            def settles_in_an_event_frame(look, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    with margins.bounded_wait(MarginKind.FRAME_QUIET, 2) as quiet:
                        while not quiet.expired:
                            due = time.monotonic() + 106
                            while time.monotonic() < due:
                                if look():
                                    return True
                    raise RuntimeError("never seen")
            def counted_inside_its_poll(seen, click, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    while not wait.expired:
                        for _ in range(3):
                            due = time.monotonic() + 107
                            while time.monotonic() < due:
                                if seen():
                                    return True
                        click()
                raise RuntimeError("never seen")
            def polled_then_returned(seen, click, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    while not wait.expired:
                        click()
                        due = time.monotonic() + 108
                        while time.monotonic() < due:
                            if seen():
                                return True
                return False
            '''), [
                "due = time.monotonic() + 101 (due lasts 101 written seconds from a clock read, and running out fails)",
                "due = time.monotonic() + 102 (due lasts 102 written seconds from a clock read, and running out fails)",
                "due = time.monotonic() + 103 (due lasts 103 written seconds from a clock read, and running out fails)",
                "due = time.monotonic() + 104 (due lasts 104 written seconds from a clock read, and running out fails)",
                "due = time.monotonic() + 105 (due lasts 105 written seconds from a clock read, and running out fails)",
                "due = time.monotonic() + 106 (due lasts 106 written seconds from a clock read, and running out fails)"])

    def test_a_popen_wait_s_expiry_and_a_logged_error_are_answered_by_their_handler(self):
        # Popen.wait(timeout=...) raises TimeoutExpired like communicate, so a TimeoutExpired
        # handler answers it (kill-and-return graces pass); log-only handlers answer nothing.
        # Handlers that store/return/yield the error do not answer it, and Event.wait returns False
        # instead of raising so generic handlers never answer it.
        self.assertEqual(self.found('''
            def graced(process):
                end = time.monotonic() + 50
                try:
                    process.wait(timeout=end - time.monotonic())
                except subprocess.TimeoutExpired:
                    process.kill()
                return process.returncode
            def logged(command):
                end = time.monotonic() + 51
                try:
                    return subprocess.run(command, timeout=end - time.monotonic())
                except subprocess.TimeoutExpired as error:
                    print(f"the command outlived its look: {error}")
                    return None
            def kept(command, errors):
                end = time.monotonic() + 52
                try:
                    subprocess.run(command, timeout=end - time.monotonic())
                except subprocess.TimeoutExpired as error:
                    errors.append(error)
                return errors
            def event_waited(ready):
                end = time.monotonic() + 53
                try:
                    ok = ready.wait(end - time.monotonic())
                except Exception:
                    ok = False
                return ok
            def handed_back(command):
                end = time.monotonic() + 54
                try:
                    subprocess.run(command, timeout=end - time.monotonic())
                except subprocess.TimeoutExpired as error:
                    return error
                return "ok"
            def yielded(command):
                end = time.monotonic() + 55
                try:
                    subprocess.run(command, timeout=end - time.monotonic())
                except subprocess.TimeoutExpired as error:
                    yield error
                return "ok"
            '''), [
                "end = time.monotonic() + 52 (end lasts 52 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 53 (end lasts 53 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 54 (end lasts 54 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 55 (end lasts 55 written seconds from a clock read, and running out fails)"])

    def test_an_answered_wait_is_still_judged_where_it_stands(self):
        # Review 162 GP.2. Under a handler that names TimeoutExpired a `wait` is read as Popen.wait's, whose expiry
        # the handler answers. An `Event.wait` there returns its expiry and raises nothing: asserted, required or
        # returned where it stands, it is judged there all the same.
        self.assertEqual(self.found('''
            def asserted(command, ready, seconds):
                end = time.monotonic() + 80
                try:
                    subprocess.run(command, timeout=seconds)
                    assert ready.wait(end - time.monotonic())
                except subprocess.TimeoutExpired:
                    pass
            def required(command, ready, seconds):
                end = time.monotonic() + 81
                try:
                    subprocess.run(command, timeout=seconds)
                    require(ready.wait(end - time.monotonic()), "never ready")
                except subprocess.TimeoutExpired:
                    pass
            def returned(command, ready, seconds):
                end = time.monotonic() + 82
                try:
                    subprocess.run(command, timeout=seconds)
                    return ready.wait(end - time.monotonic())
                except subprocess.TimeoutExpired:
                    return False
            '''), [
                "end = time.monotonic() + 80 (end lasts 80 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 81 (end lasts 81 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 82 (end lasts 82 written seconds from a clock read, and running out fails)"])

    def test_a_wait_whose_own_expiry_handler_fails_is_refused(self):
        # Review 162 GP.3, the plainest form of the pattern, unread since the lifetime reading began: a raising
        # wait's expiry handler that fails in place judges the lifetime, however it fails. A `join` reports its
        # expiry by returning, so a failing handler around it judges nothing of the lifetime.
        self.assertEqual(self.found('''
            def raised_from(command):
                end = time.monotonic() + 90
                try:
                    subprocess.run(command, timeout=end - time.monotonic())
                except subprocess.TimeoutExpired as error:
                    raise RuntimeError("the command hung") from error
            def logged_then_raised(command):
                end = time.monotonic() + 91
                try:
                    subprocess.run(command, timeout=end - time.monotonic())
                except subprocess.TimeoutExpired as error:
                    log(error)
                    raise
            def required(command):
                end = time.monotonic() + 92
                try:
                    subprocess.run(command, timeout=end - time.monotonic())
                except Exception:
                    require(False, "the command hung")
            def raised_when(command, strict):
                end = time.monotonic() + 93
                try:
                    subprocess.run(command, timeout=end - time.monotonic())
                except subprocess.TimeoutExpired:
                    if strict:
                        raise
            def joined(worker):
                end = time.monotonic() + 94
                try:
                    worker.join(max(0, end - time.monotonic()))
                except Exception:
                    raise
            '''), [
                "end = time.monotonic() + 90 (end lasts 90 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 91 (end lasts 91 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 92 (end lasts 92 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 93 (end lasts 93 written seconds from a clock read, and running out fails)"])

    def test_an_expiry_goes_to_the_first_handler_that_names_it(self):
        # Review 164 GR.2. Python hands an expiry to the first handler that catches it: a generic handler after one
        # that names the expiry never sees it. The grace below escalates on its expiry, and the generic handler that
        # fails answers every other error.
        self.assertEqual(self.found('''
            def stop(command):
                end = time.monotonic() + 110
                try:
                    subprocess.run(command, timeout=end - time.monotonic(), check=True)
                except subprocess.TimeoutExpired:
                    kill_it()
                except Exception as error:
                    raise RuntimeError("stop failed") from error
            def generic_first(command):
                end = time.monotonic() + 111
                try:
                    subprocess.run(command, timeout=end - time.monotonic())
                except Exception as error:
                    raise RuntimeError("stop failed") from error
            '''), [
                "end = time.monotonic() + 111 (end lasts 111 written seconds from a clock read, and running out fails)"])

    def test_a_raising_wait_no_handler_answers_hands_its_expiry_on(self):
        # Review 164 GR.5. A lifetime's raising wait that no expiry handler and no `suppress` in its function
        # encloses hands its expiry on to the caller as an exception, as a returned value hands a verdict on. A
        # handler for other errors only is no answer. A returning wait (`join`, `wait`) raises nothing on expiry.
        self.assertEqual(self.found('''
            def ran(command):
                end = time.monotonic() + 120
                subprocess.run(command, timeout=end - time.monotonic())
            def taken(q):
                end = time.monotonic() + 121
                item = q.get(timeout=end - time.monotonic())
                use(item)
            def started(command):
                end = time.monotonic() + 122
                try:
                    subprocess.run(command, timeout=end - time.monotonic())
                except OSError as error:
                    raise RuntimeError("could not start") from error
            def joined(worker):
                end = time.monotonic() + 123
                worker.join(max(0, end - time.monotonic()))
            def answered(command):
                end = time.monotonic() + 124
                with contextlib.suppress(subprocess.TimeoutExpired):
                    subprocess.run(command, timeout=end - time.monotonic())
            '''), [
                "end = time.monotonic() + 120 (end lasts 120 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 121 (end lasts 121 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 122 (end lasts 122 written seconds from a clock read, and running out fails)"])

    def test_each_condition_of_the_frame_s_pace_and_of_an_answered_expiry_is_held(self):
        # A poll paces only the enclosing frame's .expired (not e.g. .stopped), and inner-loop
        # breaks do not exit the poll.
        # Only a reachable handler judges expiry (a failing other-error handler beside an
        # error-keeping expiry handler does not; yielding from an iterable keeps the error).
        self.assertEqual(self.found('''
            def polls_another_attribute(seen, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    while not wait.stopped:
                        due = time.monotonic() + 130
                        while time.monotonic() < due:
                            if seen():
                                return True
                raise RuntimeError("never seen")
            def polls_another_frame(seen, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as first:
                    pass
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as second:
                    while not first.expired:
                        due = time.monotonic() + 131
                        while time.monotonic() < due:
                            if seen():
                                return True
                raise RuntimeError("never seen")
            def breaks_its_own_loop(seen, corners, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    while not wait.expired:
                        due = time.monotonic() + 132
                        while time.monotonic() < due:
                            if seen():
                                return True
                        for corner in corners:
                            if move_to(corner):
                                break
                raise RuntimeError("never seen")
            def fails_other_errors(command, errors):
                end = time.monotonic() + 133
                try:
                    subprocess.run(command, timeout=end - time.monotonic())
                except subprocess.TimeoutExpired as error:
                    errors.append(error)
                except OSError as error:
                    raise RuntimeError("could not start") from error
            def yields_from(command):
                end = time.monotonic() + 134
                try:
                    subprocess.run(command, timeout=end - time.monotonic())
                except subprocess.TimeoutExpired as error:
                    yield from (error,)
                return "ok"
            '''), [
                "due = time.monotonic() + 130 (due lasts 130 written seconds from a clock read, and running out fails)",
                "due = time.monotonic() + 131 (due lasts 131 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 134 (end lasts 134 written seconds from a clock read, and running out fails)"])

    def test_a_wait_that_is_the_whole_test_of_an_if_or_while_returns_its_expiry_there(self):
        # Review 165 GS.1. A call whose value, or its `not`, is the whole test of an `if` or `while` returns its
        # expiry there, whatever its name, as the keyword reading has it (`_quiet`): no handler need answer it. A
        # pace on a lifetime passes as its written twin does.
        self.assertEqual(self.found('''
            def take(lock, click):
                due = time.monotonic() + 1
                if not lock.acquire(timeout=due - time.monotonic()):
                    click()
            def look(guest, click):
                due = time.monotonic() + 2
                if not guest.path_exists("/run/x", timeout=due - time.monotonic()):
                    click()
            '''), [])

    def test_an_answered_wait_in_a_frame_s_poll_is_its_pace(self):
        # Review 165 GS.2. A raising wait has no loop of its own: its success is checked outside it, which no poll
        # can tell from a count or a flag. Answered inside a frame's poll, its running out goes round under the
        # frame's budget, as canon reads it, and the written number in the same place passes too.
        self.assertEqual(self.found('''
            def ran(command, seen, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    while not wait.expired:
                        due = time.monotonic() + 1
                        try:
                            subprocess.run(command, timeout=due - time.monotonic())
                        except subprocess.TimeoutExpired:
                            pass
                        if seen():
                            return True
                raise RuntimeError("never seen")
            def taken(q, wanted, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    while not wait.expired:
                        due = time.monotonic() + 2
                        try:
                            item = q.get(timeout=due - time.monotonic())
                        except queue.Empty:
                            continue
                        if item == wanted:
                            return True
                raise RuntimeError("never taken")
            def ran_until_seen(command, seen, budget):
                with margins.bounded_wait(MarginKind.UI_OUTCOME, budget) as wait:
                    while not wait.expired and not seen():
                        due = time.monotonic() + 3
                        try:
                            subprocess.run(command, timeout=due - time.monotonic())
                        except subprocess.TimeoutExpired:
                            pass
                require(seen(), "never seen")
            '''), [])

    def test_which_handler_answers_an_expiry_and_which_wait_raises_it_is_held(self):
        # A lone non-failing generic handler answers expiry, whereas a generic handler after an
        # expiry-naming tuple never sees it.
        # select/poll return expiry without needing a handler; a wait inside finally is not answered
        # by its own try's handlers.
        self.assertEqual(self.found('''
            def answered_by_any_error(command):
                end = time.monotonic() + 140
                try:
                    subprocess.run(command, timeout=end - time.monotonic())
                except Exception:
                    pass
                return "ok"
            def named_in_a_tuple(command, process):
                end = time.monotonic() + 141
                try:
                    subprocess.run(command, timeout=end - time.monotonic())
                except (subprocess.TimeoutExpired, Exception):
                    process.kill()
                except BaseException as error:
                    raise RuntimeError("stop failed") from error
            def selected(stream):
                end = time.monotonic() + 142
                ready = select.select([stream], [], [], end - time.monotonic())
            def polled(poller):
                end = time.monotonic() + 143
                events = poller.poll(max(0, end - time.monotonic()) * 1000)
            def finally_ran(command, step):
                end = time.monotonic() + 144
                try:
                    step()
                except subprocess.TimeoutExpired:
                    pass
                finally:
                    subprocess.run(command, timeout=end - time.monotonic())
            '''), [
                "end = time.monotonic() + 144 (end lasts 144 written seconds from a clock read, and running out fails)"])

    def test_each_way_a_lifetime_s_wait_ends_or_is_answered_is_held(self):
        # Loops breaking on a look or iterating items end on what they wait for, so a post-loop
        # return hands the verdict on.
        # join returns expiry (post-join return or failure judges it, no handler answers it), while
        # suppress answers a raising wait's expiry.
        self.assertEqual(self.found('''
            def breaks_on_its_look(look):
                end = time.monotonic() + 60
                while time.monotonic() < end:
                    if look():
                        break
                return look()
            def counted(look):
                end = time.monotonic() + 61
                seen = []
                for _attempt in range(5):
                    if time.monotonic() > end:
                        break
                    seen.append(look())
                return seen
            def joined_then_raised(worker):
                end = time.monotonic() + 62
                try:
                    worker.join(max(0, end - time.monotonic()))
                except Exception:
                    pass
                if worker.is_alive():
                    raise RuntimeError("the worker did not retire")
            def joined_then_returned(worker):
                end = time.monotonic() + 63
                try:
                    worker.join(max(0, end - time.monotonic()))
                except Exception:
                    pass
                return not worker.is_alive()
            def suppressed(q):
                end = time.monotonic() + 64
                with contextlib.suppress(queue.Empty):
                    return q.get(timeout=end - time.monotonic())
            '''), [
                "end = time.monotonic() + 60 (end lasts 60 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 61 (end lasts 61 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 62 (end lasts 62 written seconds from a clock read, and running out fails)",
                "end = time.monotonic() + 63 (end lasts 63 written seconds from a clock read, and running out fails)"])

    def test_a_kept_receiver_on_a_plain_connection_must_still_send_its_match(self):
        # Review 159 GM.4: a receiver kept under a name whose rule its function never sends by AddMatch gets no
        # broadcast signal all the same.
        found = [finding.split(": ", 1)[1] for finding, _rule in findings(
            "tests/vm/vm_acceptance/example.py", textwrap.dedent('''
                def listen(address, handler):
                    bus = dbus.connection.Connection(address)
                    match = bus.add_signal_receiver(handler, signal_name="Changed", bus_name=":1.4")
                    return match
                ''').encode())]
        self.assertEqual(found, [
            'match = bus.add_signal_receiver(handler, signal_name="Changed", bus_name=":1.4") '
            "(add_signal_receiver(...) on a plain connection, which sends the bus no AddMatch for it and follows no "
            "well-known sender's owner)"])

    def test_a_plain_connection_made_under_an_imported_name_is_read_as_plain(self):
        # Review 159 GM.5: dbus-python's plain connection imported as a class, or through its module under another
        # name, is the same connection, and a receiver on it the same trap.
        receiver = ('bus.add_signal_receiver(handler, signal_name="Changed", bus_name=":1.4") '
                    "(add_signal_receiver(...) on a plain connection, which sends the bus no AddMatch for it and "
                    "follows no well-known sender's owner)")
        for opening in ("from dbus.connection import Connection\nbus = Connection(address)",
                        "from dbus.connection import Connection as Plain\nbus = Plain(address)",
                        "import dbus.connection as plain\nbus = plain.Connection(address)",
                        "from dbus import connection as dc\nbus = dc.Connection(address)"):
            with self.subTest(opening=opening):
                source = opening + '\nbus.add_signal_receiver(handler, signal_name="Changed", bus_name=":1.4")\n'
                self.assertEqual([finding.split(": ", 1)[1] for finding, _rule in findings(
                    "tests/vm/vm_acceptance/example.py", source.encode())], [receiver])
        self.assertEqual(self.found('''
            from multiprocessing.connection import Connection
            channel = Connection(descriptor)
            channel.add_signal_receiver(handler)
            '''), [])

    def test_a_program_shipped_as_text_is_read_too(self):
        # As the account-session helper carried loginctl's 20 seconds into the guest.
        self.assertEqual(self.found('''
            SOURCE = r\'\'\'
            import subprocess
            def show(identity):
                return subprocess.check_output(['loginctl', 'show-session', identity], timeout=20)
            \'\'\'
            '''), ["return subprocess.check_output(['loginctl', 'show-session', identity], timeout=20) "
                   "(check_output(...) waits at most 20 written seconds)"])

    def test_derived_limits_looks_and_unlimited_waits_are_no_finding(self):
        self.assertEqual(self.found('''
            """A docstring may say timeout=20."""
            def bounded(process, deadline, watcher, sequence, seconds, arguments):
                process.wait(timeout=dilated(20))
                process.wait(timeout=event_seconds(60, "the copy"))
                process.wait(timeout=deadline.remaining)
                process.wait(timeout=max(180, boot * 20))
                process.wait(timeout=seconds)
                process.wait(timeout=arguments.seconds + 600)
                process.wait(timeout=0)
                watcher.poll(0)
                watcher.poll(-1)
                process.wait()
                sequence(observe_timeout_ms=300)
            '''), [])

    def test_the_text_that_builds_an_image_is_not_read(self):
        # Changing it would rebuild every machine's provisioned image. What the image's key reaches that is not text,
        # as the host expanding a pinned package index for the plan, is the host's own wait and is read.
        self.assertEqual(self.found('''
            class Recipe:
                def cache_identity(self, key):
                    return self.cloud_config(key), self._pinned_index(), key
                def cloud_config(self, key) -> str:
                    return "subprocess.run(['dnf', 'makecache'], timeout=600)"
                def _pinned_index(self):
                    return subprocess.run(["zstd", "-d", "index.zst"], timeout=600)
                def boot(self):
                    return subprocess.run(["true"], timeout=600)
            '''), ['return subprocess.run(["zstd", "-d", "index.zst"], timeout=600) '
                   '(run(...) waits at most 600 written seconds)',
                   'return subprocess.run(["true"], timeout=600) (run(...) waits at most 600 written seconds)'])

    def test_a_call_left_to_libdbus_s_default_is_refused_in_every_guest_program(self):
        # dbus-python uses libdbus's implicit 25 s default on Hello, bus helpers, and well-known
        # proxy/receiver owner lookups unless an explicit limit is given.
        # Calls naming a limit, unique names, the bus daemon name, and proxy method calls are
        # exempt.
        self.assertEqual(self.found('''
            PORTAL = "org.freedesktop.portal.Desktop"
            def run(portal, address, owner, session, end):
                bus = dbus.bus.BusConnection(address)
                system = dbus.SystemBus()
                portal.call(SCREENCAST, "Start", "osa{sv}", session, "", options())
                bus.get_name_owner(PORTAL)
                bus.name_has_owner("org.freedesktop.NetworkManager")
                proxy = bus.get_object(PORTAL, "/org/freedesktop/portal/desktop")
                daemon = bus.get_object("org.freedesktop.DBus", "/org/freedesktop/DBus", introspect=False)
                peer = bus.get_object(owner, "/org/freedesktop/portal/desktop", introspect=False)
                bus.add_signal_receiver(handler, signal_name="Response", bus_name="org.freedesktop.portal.Desktop")
                bus.add_signal_receiver(handler, signal_name="Response", bus_name=owner)
                bus.call_blocking(PORTAL, PATH, SCREENSHOT, "Screenshot", "u", (1,))
                bus.call_blocking(PORTAL, PATH, SCREENSHOT, "Screenshot", "u", (1,), timeout=remaining(end))
                bus.call_async(PORTAL, PATH, SCREENSHOT, "Screenshot", "u", (1,), reply, error)
                dbus.Interface(proxy, SCREENSHOT).Screenshot("", options(), timeout=remaining(end))
            '''), [
                "bus = dbus.bus.BusConnection(address) (BusConnection(...) says Hello under libdbus's 25-second default)",
                "system = dbus.SystemBus() (SystemBus(...) says Hello under libdbus's 25-second default)",
                "bus.get_name_owner(PORTAL) (get_name_owner(...) asks the bus daemon under libdbus's 25-second default)",
                'bus.name_has_owner("org.freedesktop.NetworkManager") '
                "(name_has_owner(...) asks the bus daemon under libdbus's 25-second default)",
                'proxy = bus.get_object(PORTAL, "/org/freedesktop/portal/desktop") '
                "(get_object(...) asks a well-known name's owner under libdbus's 25-second default)",
                'bus.add_signal_receiver(handler, signal_name="Response", bus_name="org.freedesktop.portal.Desktop") '
                "(add_signal_receiver(...) asks a well-known name's owner under libdbus's 25-second default)",
                'bus.call_blocking(PORTAL, PATH, SCREENSHOT, "Screenshot", "u", (1,)) '
                "(call_blocking(...) names no limit: libdbus's 25-second default)",
                'bus.call_async(PORTAL, PATH, SCREENSHOT, "Screenshot", "u", (1,), reply, error) '
                "(call_async(...) names no limit: libdbus's 25-second default)"])

    def test_a_bus_helper_is_read_only_on_a_bus_connection(self):
        # dbus-python's bus helpers are methods of its bus connections: one made in the call, one the program binds
        # to a name or an attribute, or one named a bus. A method of the same name on anything else (a registry of
        # PipeWire nodes, a name service of the test's own) asks the bus daemon nothing.
        self.assertEqual(self.found('''
            def run(registry, names, portal):
                registry.list_names()
                names.request_name("camera")
                session = dbus.SessionBus()
                session.get_name_owner("org.freedesktop.portal.Desktop")
                portal.bus.name_has_owner("org.freedesktop.portal.Desktop")
                dbus.SystemBus().list_names()
            '''), [
                "session = dbus.SessionBus() (SessionBus(...) says Hello under libdbus's 25-second default)",
                'session.get_name_owner("org.freedesktop.portal.Desktop") '
                "(get_name_owner(...) asks the bus daemon under libdbus's 25-second default)",
                'portal.bus.name_has_owner("org.freedesktop.portal.Desktop") '
                "(name_has_owner(...) asks the bus daemon under libdbus's 25-second default)",
                "dbus.SystemBus().list_names() (SystemBus(...) says Hello under libdbus's 25-second default)",
                "dbus.SystemBus().list_names() (list_names(...) asks the bus daemon under libdbus's 25-second default)"])

    def test_a_plain_connection_s_proxy_and_receiver_ask_the_bus_nothing(self):
        # On a dbus.connection.Connection, registered by a Hello of its own, a proxy of a well-known name and a
        # receiver of a well-known sender make no call: the portal client's and the camera client's receivers. The
        # receiver's AddMatch and its sender's owner are then the program's own to send and set, under its limit.
        self.assertEqual(self.found('''
            PORTAL = "org.freedesktop.portal.Desktop"
            def run(address, seconds, owner):
                bus = dbus.connection.Connection(address)
                bus.call_blocking("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "Hello", "",
                                  (), timeout=seconds)
                proxy = bus.get_object(PORTAL, "/org/freedesktop/portal/desktop", introspect=False)
                match = bus.add_signal_receiver(handler, signal_name="Response", bus_name=PORTAL)
                match.set_sender_name_owner(owner)
                bus.call_blocking("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "AddMatch",
                                  "s", (str(match),), timeout=seconds)
            '''), [])

    def test_an_own_gdbus_connection_registered_by_gdbus_s_own_hello_is_refused(self):
        # GDBus MESSAGE_BUS_CONNECTION calls Hello with a 25 s default; custom connections must use
        # AUTHENTICATION_CLIENT and send Hello with an explicit limit.
        # Shared process connections (bus_get_sync) and flags passed indirectly under another name
        # are not checked.
        self.assertEqual(self.found('''
            CONNECTION_FLAGS = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
            def connect(address, flags_handed_in, stream):
                bus = Gio.DBusConnection.new_for_address_sync(
                    address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
                named = Gio.DBusConnection.new_for_address_sync(address, CONNECTION_FLAGS, None, None)
                streamed = Gio.DBusConnection.new_sync(stream, None, Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
                Gio.DBusConnection.new_for_address(address, CONNECTION_FLAGS, None, None, connected, None)
                plain = Gio.DBusConnection.new_for_address_sync(address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT, None, None)
                handed = Gio.DBusConnection.new_for_address_sync(address, flags_handed_in, None, None)
                shared = Gio.bus_get_sync(Gio.BusType.SESSION, None)
            '''), [
                "bus = Gio.DBusConnection.new_for_address_sync( "
                "(new_for_address_sync(...) registers by GDBus's own Hello under its 25-second default)",
                "named = Gio.DBusConnection.new_for_address_sync(address, CONNECTION_FLAGS, None, None) "
                "(new_for_address_sync(...) registers by GDBus's own Hello under its 25-second default)",
                "streamed = Gio.DBusConnection.new_sync(stream, None, Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, "
                "None, None) (new_sync(...) registers by GDBus's own Hello under its 25-second default)",
                "Gio.DBusConnection.new_for_address(address, CONNECTION_FLAGS, None, None, connected, None) "
                "(new_for_address(...) registers by GDBus's own Hello under its 25-second default)"])

    def test_a_signal_subscription_beside_a_connection_registered_by_its_own_hello_is_refused(self):
        # GDBus treats a connection it did not register (AUTHENTICATION_CLIENT, then a Hello of the program's own)
        # as a peer's: it sends the bus no AddMatch, so no broadcast signal arrives, and it drops a subscription
        # that names a sender (it returns 0, with only a warning on stderr). A program sent as text opens one with
        # `registered_connection`. A program on the shared connection, which GDBus registers, subscribes as an
        # application does.
        found = findings("tests/vm/vm_acceptance/example.py", textwrap.dedent('''
            PROBE = r\'\'\'
            bus, _ = registered_connection(address, GLib.MAXINT)
            bus.signal_subscribe(None, "org.example.Iface", "Changed", "/org/example", None, 0, changed)
            \'\'\'
            def watch(address):
                own = Gio.DBusConnection.new_for_address_sync(
                    address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT, None, None)
                own.signal_subscribe(PORTAL, SETTINGS, "SettingChanged", None, None, 0, changed)
            ''').encode())
        self.assertEqual([finding.split(": ", 1)[1] for finding, _rule in found], [
            'bus.signal_subscribe(None, "org.example.Iface", "Changed", "/org/example", None, 0, changed) '
            "(signal_subscribe(...) beside a connection registered by its own Hello, which GDBus gives no match "
            "rule and no sender)",
            'own.signal_subscribe(PORTAL, SETTINGS, "SettingChanged", None, None, 0, changed) '
            "(signal_subscribe(...) beside a connection registered by its own Hello, which GDBus gives no match "
            "rule and no sender)"])
        for _finding, rule in found:
            self.assertIn("AddMatch", rule)
            self.assertIn("PublicPortal.receive", rule)
        self.assertEqual(self.found('''
            bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
            bus.signal_subscribe(PORTAL, SETTINGS, "SettingChanged", None, None, 0, changed)
            '''), [])

    def test_a_receiver_on_a_plain_connection_must_send_its_own_match_and_follow_its_sender(self):
        # dbus-python's plain Connection sends no AddMatch (so broadcasts never arrive) and matches
        # well-known sender strings literally against unique :1.x senders.
        # Receivers must pair AddMatch with resolved owner names (as Camera/portal clients do);
        # receivers whose sender is passed in are not checked for owner.
        found = findings("tests/vm/vm_acceptance/example.py", textwrap.dedent('''
            PORTAL = "org.freedesktop.portal.Desktop"
            def unsent(address):
                bus = dbus.connection.Connection(address)
                bus.add_signal_receiver(changed, signal_name="Changed", bus_name=":1.7")
            def unfollowed(bus, owner, seconds):
                match = bus.add_signal_receiver(changed, signal_name="Response", bus_name=PORTAL)
                bus.call_blocking(DAEMON, DAEMON_PATH, DAEMON, "AddMatch", "s", (str(match),), timeout=seconds)
            def received(bus, owner, seconds):
                match = bus.add_signal_receiver(changed, signal_name="Response", bus_name=PORTAL)
                match.set_sender_name_owner(owner)
                bus.call_blocking(DAEMON, DAEMON_PATH, DAEMON, "AddMatch", "s", (str(match),), timeout=seconds)
            def handed_in(bus, sender, seconds):
                match = bus.add_signal_receiver(changed, signal_name="Response", bus_name=sender)
                bus.call_blocking(DAEMON, DAEMON_PATH, DAEMON, "AddMatch", "s", (str(match),), timeout=seconds)
            ''').encode())
        self.assertEqual([finding.split(": ", 1)[1] for finding, _rule in found], [
            'bus.add_signal_receiver(changed, signal_name="Changed", bus_name=":1.7") '
            "(add_signal_receiver(...) on a plain connection, which sends the bus no AddMatch for it and follows no "
            "well-known sender's owner)",
            'match = bus.add_signal_receiver(changed, signal_name="Response", bus_name=PORTAL) '
            "(add_signal_receiver(...) on a plain connection, which sends the bus no AddMatch for it and follows no "
            "well-known sender's owner)"])
        for _finding, rule in found:
            self.assertIn("AddMatch", rule)
            self.assertIn("PublicPortal.receive", rule)

    def test_the_programs_a_guest_program_ships_as_text_and_gdbus_s_default_are_read_too(self):
        # GDBus's -1 is its own 25-second default, for a connection's call and a proxy's; GLib.MAXINT is its
        # documented no-timeout.
        source = '''
            PROBE = r\'\'\'
            import dbus
            bus = dbus.bus.BusConnection(address)
            bus.call_blocking('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'ListNames', '', ())
            \'\'\'
            def read(bus, proxy):
                bus.call_sync(NAME, PATH, INTERFACE, "ReadOne", parameters, None, Gio.DBusCallFlags.NONE, -1, None)
                bus.call_sync(NAME, PATH, INTERFACE, "ReadOne", parameters, None, Gio.DBusCallFlags.NONE, GLib.MAXINT, None)
                bus.call_sync(NAME, PATH, INTERFACE, "ReadOne", parameters, None, Gio.DBusCallFlags.NONE, timeout_msec=-1,
                              cancellable=None)
                proxy.call_sync("ReadOne", parameters, Gio.DBusCallFlags.NONE, -1, None)
            '''
        self.assertEqual(self.found(source), [
            "bus = dbus.bus.BusConnection(address) (BusConnection(...) says Hello under libdbus's 25-second default)",
            "bus.call_blocking('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'ListNames', "
            "'', ()) (call_blocking(...) names no limit: libdbus's 25-second default)",
            'bus.call_sync(NAME, PATH, INTERFACE, "ReadOne", parameters, None, Gio.DBusCallFlags.NONE, -1, None) '
            "(call_sync(...) leaves its limit to GDBus's 25-second default)",
            'bus.call_sync(NAME, PATH, INTERFACE, "ReadOne", parameters, None, Gio.DBusCallFlags.NONE, timeout_msec=-1, '
            "(call_sync(...) leaves its limit to GDBus's 25-second default)",
            'proxy.call_sync("ReadOne", parameters, Gio.DBusCallFlags.NONE, -1, None) '
            "(call_sync(...) leaves its limit to GDBus's 25-second default)"])

if __name__ == "__main__":
    unittest.main()

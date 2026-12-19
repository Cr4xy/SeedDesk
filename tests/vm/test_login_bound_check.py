"""The login bound check of scripts/login_bound_check.py.

A login that a busy machine holds back must not be ended by a clock: the broker's supervisor, the console opener
and the privileged service's client wait for events and judge a peer that neither answers nor ends on the time the
machine was free for it. `scripts/login_bound_check.py` refuses a bare wall-clock deadline in the files that decide
a login's start, and a Type=notify unit whose start a clock can end, unless a written reason says why it decides no
login's start; `make tree-check` runs it over the whole working tree in every gate. This module tests that reader
and holds the repository to it.
"""

from __future__ import annotations

import textwrap
import unittest

from tree_check_test_support import TreeCheckContractMixin
import login_bound_check  # noqa: E402
from login_bound_check import LOGIN_FILES, findings, scanned  # noqa: E402

SUPERVISOR, OPENER, LOGIN_WAITS, CLIENT, PREPARER, SPAWN, MOUNTS, ADOPTION = LOGIN_FILES


def _found(source: str, path: str) -> list[str]:
    return [finding.split(": ", 1)[1] if not path.endswith(".service") else finding
            for finding, _rule in findings(path, textwrap.dedent(source).encode())]


class TheCheckerFindsBareDeadlines(TreeCheckContractMixin, unittest.TestCase):
    check_module = login_bound_check

    def test_a_bare_deadline_in_each_place_that_decides_a_login_is_refused(self):
        # The supervisor's readiness bound, the opener's preparer wait and the
        # privileged probe's answer bound as they stood before the repair.
        self.assertEqual(_found("""
            fn supervise() {
                let abort = WATCH.deadline(Duration::from_secs(2));
            }
            """, SUPERVISOR), ["let abort = WATCH.deadline(Duration::from_secs(2));"])
        self.assertEqual(_found("""
            fn prepare(parent: &mut UnixStream) {
                parent.set_read_timeout(Some(Duration::from_secs(20)))?;
                let deadline = sys::watchdog() + timeout;
            }
            """, OPENER), ["parent.set_read_timeout(Some(Duration::from_secs(20)))?;",
                           "let deadline = sys::watchdog() + timeout;"])
        self.assertEqual(_found("""
            fn connect() -> io::Result<UnixStream> {
                let stream = crate::unix_socket::connect_with_timeout(Path::new(SOCKET_PATH), TIMEOUT)?;
                stream.set_write_timeout(Some(TIMEOUT))?;
            }
            """, CLIENT), ["let stream = crate::unix_socket::connect_with_timeout(Path::new(SOCKET_PATH), TIMEOUT)?;",
                           "stream.set_write_timeout(Some(TIMEOUT))?;"])
        self.assertEqual(len(_found("""
            fn wait() {
                if sys::ready_before(&leader, until)? {}
                let answer = channel.recv_timeout(PATIENCE);
                let bound = WATCH.within(Duration::from_secs(1));
            }
            """, LOGIN_WAITS)), 3)

    def test_a_bound_with_its_reason_or_in_a_test_module_is_accepted(self):
        self.assertEqual(_found("""
            fn end_login() {
                // login bound: a logout's cleanup, after the login ended.
                let deadline = sys::watchdog() + Duration::from_secs(26);
                let finished = sys::ready_before(&pidfd, deadline)?; // login bound: the same cleanup
                let deadline =
                    // a continued statement takes the marker above its first line
                    cleanup.unwrap_or_else(|| sys::watchdog() + Duration::from_secs(26));
            }
            #[cfg(test)]
            mod tests {
                fn helper() {
                    let deadline = WATCH.deadline(Duration::from_secs(1));
                }
            }
            """, OPENER), ["cleanup.unwrap_or_else(|| sys::watchdog() + Duration::from_secs(26));"])
        self.assertEqual(_found("""
            fn end_login() {
                // login bound: a logout's cleanup, after the login ended.
                let deadline =
                    cleanup.unwrap_or_else(|| sys::watchdog() + Duration::from_secs(26));
            }
            """, OPENER), [])

    def test_a_marker_needs_a_reason_and_only_the_named_files_are_read(self):
        self.assertEqual(len(_found("""
            fn f() {
                // login bound:
                let deadline = WATCH.deadline(Duration::from_secs(1));
            }
            """, SUPERVISOR)), 1)
        self.assertEqual(scanned(["src/compositor.rs", SUPERVISOR, "root/package/a.service", "docs/a.service"]),
                         [SUPERVISOR, "root/package/a.service"])

    def test_a_notify_units_start_ends_on_events_or_says_why_a_clock_may_end_it(self):
        unit = "root/package/console/seeddesk-login@.service"
        self.assertEqual(len(_found("[Service]\nType=notify\nTimeoutStartSec=30s\n", unit)), 1)
        self.assertEqual(len(_found("[Service]\nType=notify\nTimeoutSec=infinity\nTimeoutStartSec=5s\n", unit)), 1)
        self.assertEqual(len(_found("[Service]\nType=notify\n", unit)), 1)
        self.assertEqual(_found("[Service]\nType=notify\nTimeoutStartSec=infinity\n", unit), [])
        self.assertEqual(_found("[Service]\nType=notify\n# start bound: it announces itself at once\n", unit), [])
        self.assertEqual(len(_found("[Service]\nType=notify\n# start bound:\n", unit)), 1)
        self.assertEqual(_found("[Service]\nType=oneshot\nTimeoutStartSec=30s\n", "root/package/x/other.service"), [])
        # The display-manager route's one-shot preparer is a login's start.
        preparer = "root/package/spawner/system-seeddesk-login-preparer@.service"
        self.assertEqual(len(_found("[Service]\nType=oneshot\nTimeoutStartSec=30s\n", preparer)), 1)
        self.assertEqual(_found("[Service]\nType=oneshot\nTimeoutStartSec=infinity\n", preparer), [])

    def test_the_display_manager_routes_waits_are_read(self):
        # The preparer's request read, the supervisor's handoff and exec
        # reads, a mount recipe's answer and the session program's wait for
        # its preparer, as they stood before step 2.
        for path, line in ((LOGIN_WAITS, "connection.set_read_timeout(Some(std::time::Duration::from_secs(1)))?;"),
                           (SPAWN, "handoff.set_read_timeout(Some(Duration::from_secs(5)))?;"),
                           (SPAWN, "exec_error.set_read_timeout(Some(Duration::from_secs(5)))?;"),
                           (MOUNTS, "parent.set_read_timeout(Some(Duration::from_secs(5)))?;"),
                           (ADOPTION, "stream.set_read_timeout(Some(Duration::from_secs(30)))?;"),
                           (PREPARER, "stream.set_write_timeout(Some(std::time::Duration::from_secs(1)))?;")):
            self.assertEqual(_found(f"fn f() {{\n    {line}\n}}\n", path), [line], path)


class TheCheckerFindsBoundsSetOnAConnection(unittest.TestCase):
    def test_a_call_timeout_set_on_a_connection_is_refused(self):
        # Guards against the 0.5s global logind D-Bus timeout inherited by every login call: it is
        # resolved via Self::symbol("sd_bus_set_method_call_timeout") and called through a function
        # pointer rather than at call sites.
        self.assertEqual(_found("""
            fn open() {
                let timeout: unsafe extern "C" fn(*mut c_void, u64) -> c_int =
                    Self::symbol(library, c"sd_bus_set_method_call_timeout")?;
                checked(timeout(value.bus, 500_000))?;
            }
            """, LOGIN_WAITS), ['Self::symbol(library, c"sd_bus_set_method_call_timeout")?;'])
        self.assertEqual(_found("""
            fn wait() {
                let wait: Wait = Self::symbol(library, c"sd_bus_wait")?;
            }
            """, LOGIN_WAITS), ['let wait: Wait = Self::symbol(library, c"sd_bus_wait")?;'])
        self.assertEqual(len(_found("""
            fn bind() {
                libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_RCVTIMEO, value, size);
                libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_SNDTIMEO, value, size);
            }
            """, SUPERVISOR)), 2)

    def test_a_timeout_passed_as_a_value_is_refused_and_none_is_not(self):
        # The privileged client's `set_read_timeout(bound)` with `bound` an
        # Option, as it stood: the first pattern saw only a written `Some(`.
        self.assertEqual(_found("""
            fn connect(bound: Option<Duration>) {
                stream.set_read_timeout(bound)?;
                stream.set_write_timeout(None)?;
            }
            """, CLIENT), ["stream.set_read_timeout(bound)?;"])

    def test_a_poll_with_a_timeout_is_refused_and_one_without_is_not(self):
        self.assertEqual(_found("""
            fn watch() {
                let result = unsafe { libc::poll(watches.as_mut_ptr(), watches.len() as _, timeout) };
                unsafe { libc::poll(&raw mut watch, 1, -1) };
                sys::poll_ready(std::slice::from_mut(&mut watch), 0)?;
                match sys::poll_ready(
                    &mut watches,
                    250,
                ) {}
            }
            """, SUPERVISOR), ["let result = unsafe { libc::poll(watches.as_mut_ptr(), watches.len() as _, timeout) };",
                               "match sys::poll_ready("])

    def test_a_method_named_poll_is_defined_without_being_taken_for_the_system_call(self):
        # A protocol reader's `poll` takes what has arrived on a nonblocking
        # stream; its definition calls nothing and bounds nothing.
        self.assertEqual(_found("""
            impl ExecError {
                fn poll(&mut self, stream: &mut impl Read) -> io::Result<Option<()>> {
                    match stream.read(&mut self.bytes) {}
                }
                pub(crate) fn poll_ready(&mut self, stream: &mut UnixStream) -> io::Result<bool> {}
            }
            """, SPAWN), [])

    def test_a_poll_call_beside_a_method_named_poll_is_still_refused(self):
        self.assertEqual(_found("""
            impl ExecError {
                fn poll(&mut self, stream: &mut impl Read) -> io::Result<Option<()>> {}
            }
            fn watch() {
                let ready = poll(&mut watches, timeout);
            }
            """, SPAWN), ["let ready = poll(&mut watches, timeout);"])

    def test_a_definition_whose_body_calls_poll_at_once_is_still_refused(self):
        self.assertEqual(_found("""
            fn wait(watches: &mut [PollFd]) -> io::Result<usize> {
                sys::poll_ready(watches, timeout)
            }
            fn look(watches: &mut [PollFd]) -> io::Result<usize> { sys::poll_ready(watches, 250) }
            """, SPAWN), ["sys::poll_ready(watches, timeout)",
                          "fn look(watches: &mut [PollFd]) -> io::Result<usize> { sys::poll_ready(watches, 250) }"])


if __name__ == "__main__":
    unittest.main()

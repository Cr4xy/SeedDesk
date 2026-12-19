"""
Tests scripts/guest_wait_bound_check.py (enforced in every gate by make tree-check).
Refuses guest-side bounds in harnessed commands/scripts: a terminal timeout 90 once fired during a
129 s harness step, leaving the harness waiting 300 s for a dead receipt.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin, UnreadableFileContractMixin
import guest_wait_bound_check as check  # noqa: E402

PATH = "tests/vm/vm_acceptance/fixture_backend.py"


class ATypedCommandWaitsForItsEventAlone(
    TreeCheckContractMixin, ScannedPathsContractMixin, UnreadableFileContractMixin, unittest.TestCase
):
    check_module = check
    default_path = PATH
    split_finding = False
    scanned_cases = [(
        ["scripts/tool.py", "tests/vm/test_x.py", "tests/vm/vm_acceptance/x.py", "tools/y/z.py"],
        ["tests/vm/vm_acceptance/x.py", "tools/y/z.py"],
    )]
    unreadable_samples = (b"def broken(:\n    type_text(guest, 'timeout 5 true')\n",)
    unreadable_expected = (f"{PATH}: cannot be read (SyntaxError)",)

    def test_a_timeout_in_a_typed_command_is_refused(self):
        self.assertEqual(self.found('''
            fx.exchange({"operation": "type_text", "window": 7,
                         "text": (f"if timeout 90 sh -c 'touch {READY} && "
                                  f"while test ! -e {EXIT}; do sleep 0.1; done'; then exit; fi\\\\n")},  # sleep: exempt an example this rule reads; nothing runs it
                        deadline=d(60))
            type_terminal_command(guest, f"timeout {seconds} python3 client.py")
        '''), [f"{PATH}:2: a command typed into the guest carries a bound of its own (timeout)",
               f"{PATH}:6: a command typed into the guest carries a bound of its own (timeout)"])

    def test_a_counted_loop_in_a_submitted_command_is_refused(self):
        self.assertEqual(self.found('''
            submit_terminal_command(guest, "for _ in $(seq 40); do test -e x && break; sleep 0.1; done", marker)  # sleep: exempt an example this rule reads; nothing runs it
            bridge.submit_terminal(terminal, line, marker, deadline=bound)
            line = 'n=0; until test -e x; do n=$((n + 1)); test "$n" -lt 9 || exit 1; sleep 0.1; done'  # sleep: exempt an example this rule reads; nothing runs it
        '''), [f"{PATH}:2: a command typed into the guest carries a bound of its own (a counted loop)",
               f"{PATH}:3: a command typed into the guest carries a bound of its own (a counted loop)"])

    def test_a_counted_loop_in_a_script_written_for_the_guest_is_refused(self):
        self.assertEqual(self.found('''
            script = f"""#!/bin/sh
            count=0
            while :; do
                xwininfo -name {name} && break
                count=$((count + 1))
                test "$count" -lt 400
                sleep 0.1  # sleep: exempt an example this rule reads; nothing runs it
            done
            """
        '''), [f"{PATH}:2: a script written for the guest carries a bound of its own (a counted loop)"])

    def test_a_bound_passed_to_a_function_that_writes_a_script_is_refused(self):
        # Review 119 DX.3: the input clients' launchers before item 48's repair. `start` writes a `#!` launcher
        # from its parameter, so what its callers pass is the script.
        self.assertEqual(self.found('''
            def start_input_client(parameters, *, deadline):
                def start(command):
                    launcher = "#!/bin/sh\\nexec " + command + f" > {INPUT_CLIENT_LOG} 2>&1\\n"
                    guest.ssh(f"printf %s {shlex.quote(launcher)} > /home/seedtest/wc-start")
                    type_text(guest, "/home/seedtest/wc-start &")

                if toolkit == "browser":
                    start(f"timeout {lifetime} python3 {INPUT_CLIENT_SCRIPT} browser {path}")
                    command = (f"timeout {lifetime} /opt/seeddesk/browser/chrome-linux64/chrome " + url)
                else:
                    command = f"env GDK_BACKEND=wayland timeout {lifetime} python3 {INPUT_CLIENT_SCRIPT}"
                start(command)
        '''), [f"{PATH}:9: a script written for the guest carries a bound of its own (timeout)",
               f"{PATH}:13: a script written for the guest carries a bound of its own (timeout)"])

    def test_a_script_function_fed_without_a_bound_is_accepted(self):
        self.assertEqual(self.found('''
            def launch(guest, path):
                def start(command):
                    guest.ssh("printf %s " + shlex.quote("#!/bin/sh\\nexec " + command) + " > x")
                start(f"python3 client.py {path}")
        '''), [])

    def test_waiting_for_the_event_alone_is_accepted(self):
        self.assertEqual(self.found('''
            fx.exchange({"operation": "type_text", "window": 7,
                         "text": f"touch {READY} && while test ! -e {EXIT}; do sleep 0.1; done && exit\\\\n"},  # sleep: exempt an example this rule reads; nothing runs it
                        deadline=d(60))
            submit_terminal_command(guest, f"sh {name}", answer, seconds=20)
            script = "#!/bin/sh\\nwhile ! test -e stop; do read -r _ < fifo; done\\n"
            guest.ssh(f"timeout {call_seconds} /opt/seeddesk/seeddeskctl ui-inventory")
            guest.ssh(f"for _ in $(seq {looks}); do {condition} && exit 0; sleep 0.1; done")  # sleep: exempt an example this rule reads; nothing runs it
        '''), [])

    def test_unit_tests_are_not_checked_by_findings(self):
        source = 'type_text(guest, "timeout 5 sh -c true")\n'
        self.assertEqual(self.found(source, "tests/vm/test_window_control_scenario.py"), [])


if __name__ == "__main__":
    unittest.main()

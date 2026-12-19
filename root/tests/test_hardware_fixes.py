"""Root's own reader and publisher of the account's declarative hardware fixes."""

import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import atomic_file  # noqa: E402
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "setup"))
import hardware_fixes  # noqa: E402

YOGA = {
    "version": 1,
    "title": "Bass speakers",
    "match": {"dmi": {"sys_vendor": "LENOVO"}},
    "actions": [
        {"kind": "module-option", "module": "snd_sof_intel_hda_generic",
         "option": "hda_model", "value": "alc287-yoga9-bass-spk-pin"},
        {"kind": "device-property", "usb": "0b05:1a30",
         "property": "ID_INPUT_TOUCHPAD_INTEGRATION", "value": "internal"},
    ],
}
MODPROBE = "etc/modprobe.d/seeddesk-fix-yoga.conf"
UDEV = "etc/udev/rules.d/90-seeddesk-fix-yoga.rules"


def fix(name, document):
    text = json.dumps(document)
    return dict(name=name, sha256=hashlib.sha256(text.encode()).hexdigest(), text=text)


class HardwareFixTests(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.host = Path(self.scratch.name)
        os.chmod(self.host, 0o755)
        (self.host / "sys/class/dmi/id").mkdir(parents=True)
        atomic_file.write_text(self.host / "sys/class/dmi/id/sys_vendor", "LENOVO\n")
        for directory in ("etc/modprobe.d", "etc/udev/rules.d", "var/lib/seeddesk"):
            (self.host / directory).mkdir(parents=True)

    def tearDown(self):
        self.scratch.cleanup()

    def apply(self, entries, answer=True):
        """Apply as a person answering `answer`; returns everything printed and
        how many times the run asked."""
        output = io.StringIO()
        asked = []

        def confirm():
            asked.append(output.getvalue())
            self.written_before_answer = sorted(str(path.relative_to(self.host)) for directory in
                                                ("etc/modprobe.d", "etc/udev/rules.d", "var/lib/seeddesk")
                                                for path in (self.host / directory).iterdir())
            return answer
        with contextlib.redirect_stderr(output), contextlib.redirect_stdout(output):
            approved = hardware_fixes.review(entries, confirm=confirm, host=self.host, owner=os.geteuid())
            hardware_fixes.apply(entries, approved=approved, host=self.host, owner=os.geteuid())
        self.asked = asked
        return output.getvalue()

    def record(self):
        return json.loads((self.host / hardware_fixes.RECORD).read_text())

    def test_a_matching_fix_becomes_exactly_its_drop_ins_and_is_recorded(self):
        self.apply([fix("yoga", YOGA)])
        options = (self.host / MODPROBE).read_text().splitlines()
        self.assertEqual(options[1:], ["options snd_sof_intel_hda_generic hda_model=alc287-yoga9-bass-spk-pin"])
        rules = (self.host / UDEV).read_text().splitlines()
        self.assertEqual(rules[1:], ['ACTION=="add|change", SUBSYSTEM=="input", SUBSYSTEMS=="usb", '
                                     'ATTRS{idVendor}=="0b05", ATTRS{idProduct}=="1a30", '
                                     'ENV{ID_INPUT_TOUCHPAD_INTEGRATION}="internal"'])
        self.assertEqual(oct((self.host / MODPROBE).stat().st_mode & 0o777), "0o644")
        record = self.record()
        self.assertEqual(record["applied"]["yoga"]["state"], "complete")
        self.assertEqual(set(record["applied"]["yoga"]["files"]), {MODPROBE, UDEV})
        self.assertEqual(oct((self.host / hardware_fixes.RECORD).stat().st_mode & 0o777), "0o644",
                         "the account reads what was applied")

    def test_a_fix_for_another_computer_is_left_out_but_remembered_as_read(self):
        other = dict(YOGA, match={"dmi": {"sys_vendor": "ASUSTeK"}})
        self.apply([fix("yoga", other)])
        self.assertFalse((self.host / MODPROBE).exists())
        self.assertIn("yoga", self.record()["sources"])
        self.assertEqual(self.record()["applied"], {})

    def test_a_removed_fix_is_taken_back_and_an_edited_drop_in_is_kept(self):
        self.apply([fix("yoga", YOGA)])
        atomic_file.write_text(self.host / UDEV, "# edited by the administrator\n")
        message = self.apply([])
        self.assertFalse((self.host / MODPROBE).exists(), "unchanged bytes are SeedDesk's to remove")
        self.assertTrue((self.host / UDEV).exists(), "edited bytes are kept")
        self.assertIn("changed since SeedDesk wrote it", message)
        self.assertEqual(self.record(), {"version": 1, "sources": {}, "applied": {}})

    def test_a_file_seeddesk_did_not_write_is_never_replaced(self):
        atomic_file.write_text(self.host / MODPROBE, "options something else\n")
        message = self.apply([fix("yoga", YOGA)])
        self.assertEqual((self.host / MODPROBE).read_text(), "options something else\n")
        self.assertIn("is not SeedDesk's", message)
        self.assertNotIn("yoga", self.record()["applied"])

    def test_nothing_in_a_fix_can_become_more_than_its_lines(self):
        for action in (
            {"kind": "module-option", "module": "x", "option": "y", "value": "1\ninstall x /bin/sh"},
            {"kind": "module-option", "module": "x", "option": "y", "value": "1 install"},
            {"kind": "block-module", "module": "x;y"},
            {"kind": "device-property", "pci": "8086:7728", "property": "SYSTEMD_WANTS", "value": "x"},
            {"kind": "device-property", "pci": "8086:7728", "property": "ID_INPUT_X", "value": 'a", RUN+="/bin/sh'},
            {"kind": "device-property", "pci": "8086:7728", "usb": "0b05:1a30",
             "property": "ID_INPUT_X", "value": "1"},
            {"kind": "shell", "command": "true"},
        ):
            with self.subTest(action=action):
                with self.assertRaises(hardware_fixes.Invalid):
                    hardware_fixes.parse("probe", json.dumps(dict(YOGA, actions=[action])))
        with self.assertRaises(hardware_fixes.Invalid):
            hardware_fixes.parse("everywhere", json.dumps(dict(YOGA, match={})))
        with self.assertRaises(hardware_fixes.Invalid):
            hardware_fixes.parse("big", json.dumps(dict(YOGA, title="x" * 5000)))
        message = self.apply([fix("bad", dict(YOGA, actions=[{"kind": "shell"}]))])
        self.assertIn("Hardware fix bad was not applied", message)
        self.assertEqual(list((self.host / "etc/modprobe.d").iterdir()), [])

    def test_the_accounts_reply_is_bounded_and_well_formed(self):
        many = [fix(f"fix-{index}", YOGA) for index in range(hardware_fixes.MAX_FIXES + 1)]
        for entries in (many, [dict(name="Bad Name", sha256="0" * 64, text="{}")], "not a list"):
            with self.subTest(entries=str(entries)[:40]):
                with self.assertRaises(ValueError):
                    hardware_fixes.received(entries)

    def test_every_fix_is_listed_with_its_lines_before_the_question(self):
        other = dict(YOGA, title="Elsewhere", match={"dmi": {"sys_vendor": "ASUSTeK"}})
        self.apply([fix("yoga", YOGA), fix("other", other),
                    fix("bad", dict(YOGA, actions=[{"kind": "shell"}]))])
        self.assertEqual(len(self.asked), 1, "one question covers the whole listing")
        listing = self.asked[0]
        for expected in ("yoga (Bass speakers), new or changed:",
                         "/" + MODPROBE,
                         "options snd_sof_intel_hda_generic hda_model=alc287-yoga9-bass-spk-pin",
                         "/" + UDEV,
                         'ENV{ID_INPUT_TOUCHPAD_INTEGRATION}="internal"',
                         "other (Elsewhere): not for this computer; it writes nothing.",
                         'bad: not applied: "shell" is not a kind of change a fix can make.'):
            self.assertIn(expected, listing)
        self.assertEqual(self.written_before_answer, [], "nothing is written before the yes")
        self.assertTrue((self.host / MODPROBE).exists())
        self.assertEqual(set(self.record()["sources"]), {"yoga", "other", "bad"})

    def test_a_no_changes_nothing_and_keeps_setup_due(self):
        self.apply([fix("yoga", YOGA)])
        applied = self.record()
        changed = dict(YOGA, actions=[{"kind": "block-module", "module": "clevo_xsm_wmi"}])
        message = self.apply([fix("yoga", changed), fix("new", YOGA)], answer=False)
        self.assertIn("Hardware fixes were left as they were.", message)
        self.assertIn("ARGS=--apply-hardware-fixes", message)
        self.assertEqual(self.record(), applied, "the old sources keep root work due for the change")
        self.assertIn("options snd_sof_intel_hda_generic", (self.host / MODPROBE).read_text())
        self.assertFalse((self.host / "etc/modprobe.d/seeddesk-fix-new.conf").exists())

    def test_an_applied_fix_or_a_removal_asks_nothing(self):
        self.apply([fix("yoga", YOGA)])
        message = self.apply([fix("yoga", YOGA)], answer=False)
        self.assertEqual((self.asked, message), ([], ""), "an unchanged fix is neither listed nor asked about")
        self.apply([], answer=False)
        self.assertEqual(self.asked, [], "taking SeedDesk's own files back needs no yes")
        self.assertFalse((self.host / MODPROBE).exists())
        self.assertEqual(self.record(), {"version": 1, "sources": {}, "applied": {}})

    def test_only_the_lines_shown_are_written(self):
        quiet = io.StringIO()
        with contextlib.redirect_stdout(quiet), contextlib.redirect_stderr(quiet):
            approved = hardware_fixes.review([fix("yoga", YOGA)], confirm=lambda: True,
                                             host=self.host, owner=os.geteuid())
        self.assertEqual(set(approved), {"yoga"})
        changed = dict(YOGA, actions=[{"kind": "block-module", "module": "usbhid"}])
        output = io.StringIO()
        with contextlib.redirect_stderr(output):
            self.assertFalse(hardware_fixes.apply([fix("yoga", changed)], approved=approved,
                                                  host=self.host, owner=os.geteuid()))
        self.assertIn("changed after they were shown, so none was applied", output.getvalue())
        self.assertFalse((self.host / hardware_fixes.RECORD).exists())
        self.assertFalse((self.host / MODPROBE).exists())

    def test_a_damaged_record_is_reported_once_and_nothing_is_asked(self):
        atomic_file.write_text(self.host / hardware_fixes.RECORD, "not json\n")
        message = self.apply([fix("yoga", YOGA)])
        self.assertEqual(self.asked, [])
        self.assertEqual(message.count("for review and changed no hardware fix"), 1)
        self.assertFalse((self.host / MODPROBE).exists())

    def test_a_fix_blocked_by_a_foreign_file_is_not_asked_about(self):
        atomic_file.write_text(self.host / MODPROBE, "options something else\n")
        self.apply([fix("yoga", YOGA)], answer=False)
        self.assertEqual(self.asked, [])

    def test_a_title_cannot_hide_the_lines_from_the_terminal(self):
        self.apply([fix("yoga", dict(YOGA, title="Speakers\x1b[2J\x1b[H\u202e\r"))])
        self.assertIn("yoga (Speakers?[2J?[H?), new or changed:", self.asked[0])
        self.assertNotIn("\x1b", self.asked[0])

    def test_a_reason_cannot_hide_the_lines_from_the_terminal(self):
        hidden = "\u001b[3A\u001b[J\r"
        invalid = [
            fix("kind", dict(YOGA, actions=[{"kind": "x" + hidden}])),
            dict(name="twice", sha256="0" * 64,
                 text='{"version": 1, "%s": 1, "%s": 2}' % (json.dumps(hidden)[1:-1], json.dumps(hidden)[1:-1])),
            fix("field", dict(YOGA, match={"dmi": {"sys_vendor": "LENOVO", "x" + hidden: "y"}})),
        ]
        # Listed beside a fix that is shown, then reported by apply alone.
        for entries in ([fix("yoga", YOGA), *invalid], invalid):
            with self.subTest(listed=len(entries)):
                message = self.apply(entries)
                printed = "".join(self.asked) + message
                self.assertNotIn("\x1b", printed)
                self.assertNotIn("\r", printed)
                listed = len(entries) > len(invalid)
                for name in ("kind", "twice", "field"):
                    self.assertIn(f"{name}: not applied" if listed else f"Hardware fix {name} was not applied",
                                  printed)
                for reason in ('"x?[3A?[J?" is not a kind of change a fix can make', '"?[3A?[J?" appears twice',
                               '"x?[3A?[J?" is not an identity field a fix can match'):
                    self.assertIn(reason, printed)
                if listed:
                    self.assertIn("      options snd_sof_intel_hda_generic hda_model=alc287-yoga9-bass-spk-pin",
                                  self.asked[0])
                    self.assertIn("    /" + MODPROBE, self.asked[0])

    def test_the_lines_a_yes_writes_come_last_and_reasons_stay_short(self):
        kind, twice, field, module = ("word " * 740, "k" * 1900, "d" * 3700, "m" * 3700)
        text = '{"version": 1, "%s": 1, "%s": 2}' % (twice, twice)
        entries = [
            fix("aa", YOGA),
            fix("zz-kind", dict(YOGA, actions=[{"kind": kind}])),
            dict(name="zz-twice", sha256=hashlib.sha256(text.encode()).hexdigest(), text=text),
            fix("zz-field", dict(YOGA, match={"dmi": {field: "y"}})),
            fix("zz-module", dict(YOGA, actions=[{"kind": "module-option", "module": module,
                                                  "option": "o", "value": "v"}])),
            fix("zz-other", dict(YOGA, title="t" * 120, match={"dmi": {"sys_vendor": "ASUSTeK"}})),
        ]
        for entry in entries:
            self.assertLessEqual(len(entry["text"].encode()), hardware_fixes.MAX_TEXT, entry["name"])
        message = self.apply(entries)
        printed = self.asked[0] + message
        for reason in (f'zz-kind: not applied: "{kind[:64]}…" is not a kind of change a fix can make.',
                       f'zz-twice: not applied: "{twice[:64]}…" appears twice.',
                       f'zz-field: not applied: "{field[:64]}…" is not an identity field a fix can match.',
                       f'zz-module: not applied: the option for "{module[:64]}…" has characters a fix may not use.'):
            self.assertIn(reason, printed, "the reason comes from the file's text, not its size")
        for line in printed.splitlines():
            if "not applied" in line:
                self.assertLessEqual(len(line), 200, line[:80])
        self.assertEqual(self.asked[0].splitlines()[-6:], [
            "  aa (Bass speakers), new or changed:",
            "    /etc/modprobe.d/seeddesk-fix-aa.conf",
            "      options snd_sof_intel_hda_generic hda_model=alc287-yoga9-bass-spk-pin",
            "    /etc/udev/rules.d/90-seeddesk-fix-aa.rules",
            '      ACTION=="add|change", SUBSYSTEM=="input", SUBSYSTEMS=="usb", ATTRS{idVendor}=="0b05", '
            'ATTRS{idProduct}=="1a30", ENV{ID_INPUT_TOUCHPAD_INTEGRATION}="internal"',
            "A yes writes the 2 lines of these new or changed fixes into 2 files: aa.",
        ])

    def test_the_answer_is_a_typed_yes_or_the_explicit_option(self):
        class Terminal(io.StringIO):
            def __init__(self, text="", tty=True):
                super().__init__(text)
                self.tty = tty

            def isatty(self):
                return self.tty
        for typed, expected in (("yes\n", True), ("y\n", False), ("no\n", False), ("", False)):
            with self.subTest(typed=typed):
                output = Terminal()
                self.assertIs(hardware_fixes.confirmation(accepted=False, input=Terminal(typed), output=output)(),
                              expected)
                self.assertIn("Type yes to continue", output.getvalue())
        for input_tty, output_tty in ((False, True), (True, False)):
            with self.subTest(input_tty=input_tty, output_tty=output_tty):
                source, output = Terminal("yes\n", input_tty), Terminal(tty=output_tty)
                self.assertFalse(hardware_fixes.confirmation(accepted=False, input=source, output=output)())
                self.assertIn("no terminal to confirm them in", output.getvalue())
                self.assertEqual(source.tell(), 0, "a run without a terminal reads no answer")
        output = Terminal(tty=False)
        source = Terminal("", tty=False)
        self.assertTrue(hardware_fixes.confirmation(accepted=True, input=source, output=output)())
        self.assertIn("--apply-hardware-fixes", output.getvalue())

    def test_nothing_is_written_when_there_is_nothing_to_record(self):
        self.apply([])
        self.assertFalse((self.host / hardware_fixes.RECORD).exists())

    def test_an_edited_drop_in_is_never_overwritten_even_when_desired_digest_matches_recorded(self):
        self.apply([fix("yoga", YOGA)])
        edited = "# administrator edited modprobe drop-in\n"
        atomic_file.write_text(self.host / MODPROBE, edited)
        record = self.record()
        _, _, lines = hardware_fixes.parse("yoga", json.dumps(YOGA))
        desired = hardware_fixes.contents("yoga", lines)
        self.assertEqual(hardware_fixes.blocked(record, "yoga", desired, self.host), MODPROBE)
        message = self.apply([fix("yoga", YOGA)], answer=True)
        self.assertEqual(self.asked, [], "blocked edited fix must not prompt to overwrite")
        self.assertEqual((self.host / MODPROBE).read_text(), edited)
        self.assertIn("changed since SeedDesk wrote it", message)
        self.assertIn("exists and is not SeedDesk's", message)
        # Even a direct apply with pre-approved desired bytes never overwrites live edits.
        output = io.StringIO()
        with contextlib.redirect_stderr(output):
            hardware_fixes.apply([fix("yoga", YOGA)], approved={"yoga": desired},
                                 host=self.host, owner=os.geteuid())
        self.assertEqual((self.host / MODPROBE).read_text(), edited)

    def test_refusing_an_edited_or_foreign_drop_in_preserves_untouched_sibling_provenance(self):
        self.apply([fix("yoga", YOGA)])
        edited = "# administrator edited modprobe drop-in\n"
        atomic_file.write_text(self.host / MODPROBE, edited)
        self.apply([fix("yoga", YOGA)], answer=True)
        record = self.record()
        self.assertIn("yoga", record["applied"], "untouched sibling drop-in must stay tracked")
        self.assertEqual(set(record["applied"]["yoga"]["files"]), {UDEV})
        self.assertEqual((self.host / MODPROBE).read_text(), edited)
        self.assertTrue((self.host / UDEV).exists())
        # Removing the fix later still takes back the untouched sibling and leaves the edit.
        self.apply([], answer=False)
        self.assertTrue((self.host / MODPROBE).exists())
        self.assertEqual((self.host / MODPROBE).read_text(), edited)
        self.assertFalse((self.host / UDEV).exists())
        self.assertEqual(self.record(), {"version": 1, "sources": {}, "applied": {}})

        # Adding a second drop-in blocked by a pre-existing foreign file also keeps the first tracked.
        (self.host / MODPROBE).unlink()
        modprobe_only = dict(YOGA, actions=[YOGA["actions"][0]])
        self.apply([fix("yoga", modprobe_only)])
        self.assertEqual(set(self.record()["applied"]["yoga"]["files"]), {MODPROBE})
        atomic_file.write_text(self.host / UDEV, "# pre-existing foreign udev rule\n")
        message = self.apply([fix("yoga", YOGA)], answer=True)
        self.assertIn("exists and is not SeedDesk's", message)
        self.assertEqual((self.host / UDEV).read_text(), "# pre-existing foreign udev rule\n")
        self.assertEqual(set(self.record()["applied"]["yoga"]["files"]), {MODPROBE})
        self.apply([], answer=False)
        self.assertFalse((self.host / MODPROBE).exists())
        self.assertEqual((self.host / UDEV).read_text(), "# pre-existing foreign udev rule\n")

    def test_account_hardware_fixes_is_fail_closed_for_read_and_enumeration_errors(self):
        import types
        from unittest.mock import patch
        import root_work_status
        import root_setup_account

        with tempfile.TemporaryDirectory() as temporary:
            home = Path(temporary)
            account = types.SimpleNamespace(pw_dir=str(home))
            fixes_dir = home / root_work_status.HARDWARE_FIXES
            with patch.object(root_work_status.pwd, "getpwuid", return_value=account):
                # Absent optional directory is legitimately empty.
                self.assertEqual(root_work_status.account_hardware_fixes(), [])

                # A dangling symlink at the directory fails closed instead of pretending empty.
                fixes_dir.parent.mkdir(parents=True)
                fixes_dir.symlink_to(home / "unmounted-target")
                with self.assertRaises(FileNotFoundError):
                    root_work_status.account_hardware_fixes()
                fixes_dir.unlink()

                # A non-directory at the fixes path raises NotADirectoryError.
                atomic_file.write_text(fixes_dir, "not a dir\n")
                with self.assertRaises(NotADirectoryError):
                    root_work_status.account_hardware_fixes()
                fixes_dir.unlink()

                fixes_dir.mkdir()
                # Sort order compares stem without .json so "a" precedes "a-b".
                atomic_file.write_text(fixes_dir / "a.json", '{"version":1}')
                atomic_file.write_text(fixes_dir / "a-b.json", '{"version":1}')
                self.assertEqual([name for name, _ in root_work_status.account_hardware_fixes()], ["a", "a-b"])

                # One unreadable fix file fails the entire read instead of dropping it as removed.
                unreadable = fixes_dir / "a-b.json"
                unreadable.chmod(0o000)
                try:
                    with self.assertRaises(PermissionError):
                        root_work_status.account_hardware_fixes()
                    # And root_setup_account.serve reports an error over the channel rather than partial fixes.
                    replies = []
                    with patch("channel.read", side_effect=[{"operation": "hardware-fixes"}, {"operation": "finish"}]), \
                            patch("channel.write", side_effect=lambda _ch, value: replies.append(value)):
                        root_setup_account.serve(Path("/unused"), "install", types.SimpleNamespace(install_only=False, accept_known_advisories=False, accept_unreadable_audits=False), None)
                    self.assertEqual(len(replies), 2)
                    self.assertEqual(set(replies[0]), {"error"})
                    self.assertNotIn("fixes", replies[0])
                finally:
                    unreadable.chmod(0o644)

                # A broken symlink with a valid fix name fails closed rather than silently dropping it.
                (fixes_dir / "a-b.json").unlink()
                (fixes_dir / "a-b.json").symlink_to(home / "missing-fix.json")
                with self.assertRaises(FileNotFoundError):
                    root_work_status.account_hardware_fixes()
                (fixes_dir / "a-b.json").unlink()

                # An unreadable directory fails closed instead of returning empty.
                fixes_dir.chmod(0o000)
                try:
                    with self.assertRaises(PermissionError):
                        root_work_status.account_hardware_fixes()
                finally:
                    fixes_dir.chmod(0o755)


if __name__ == "__main__":
    unittest.main()

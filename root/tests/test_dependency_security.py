"""The privileged dependency check's override for a person's own root setup.

ACCEPT_KNOWN_ADVISORIES=1 on sudo make run-fast or sudo make run lets the
maintenance build continue past a known security advisory, and past nothing
else. These fixtures are root's own: no user-space code is imported.
"""
import sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from contextlib import redirect_stderr, redirect_stdout
from dataclasses import replace
from datetime import date, datetime, timedelta, timezone
import io
import json
import tempfile
import unittest
from unittest import mock

import atomic_file
import crate_standing
import dependency_security

NOW = datetime(2026, 8, 14, 20, 0, tzinfo=timezone.utc)
CHECKSUM = "a" * 64
ESTABLISHED = crate_standing.Verdict("dependents", date(2019, 1, 1), 300_000_000, 4000)
UNESTABLISHED = crate_standing.Verdict("", date(2026, 6, 1), 1200, 0)


class Standing:
    def __init__(self, verdict):
        self.verdict = verdict

    def table(self, names, now):
        return crate_standing.StandingTable({name: self.verdict for name in names}, dump_time=NOW)


class Records:
    """Public records for one locked crate, `alpha 1.0.0`."""

    def __init__(self, *, advisories=(), verdict=ESTABLISHED, checksum=CHECKSUM, yanked=False,
                 published="2026-01-01T00:00:00Z"):
        self.advisories = {advisory["id"]: advisory for advisory in advisories}
        self.standing = Standing(verdict)
        self.index = (json.dumps({"name": "alpha", "vers": "1.0.0", "deps": [], "cksum": checksum,
                                  "features": {}, "yanked": yanked, "pubtime": published}) + "\n").encode()

    def registry_index(self, package):
        return self.index

    def osv_query(self, packages):
        return {"results": [{"vulns": [{"id": identifier} for identifier in self.advisories]}]}

    def osv_advisory(self, advisory):
        return self.advisories[advisory]

    def crate_standing_source(self):
        return self.standing


def advisory(identifier, summary):
    return {"id": identifier, "summary": summary,
            "affected": [{"package": {"ecosystem": "crates.io", "name": "alpha"}}]}


VULNERABILITY = advisory("RUSTSEC-2026-0101", "an out-of-bounds read")
MALICIOUS = advisory("MAL-2026-0101", "malicious package")


class PrecheckFixture(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.manifest = self.root / "Cargo.toml"
        atomic_file.write_text(self.manifest, '[package]\nname = "fixture"\nversion = "0.1.0"\n')
        atomic_file.write_text(self.root / "Cargo.lock",
                               'version = 4\n\n[[package]]\nname = "alpha"\nversion = "1.0.0"\n'
                               'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
                               f'checksum = "{CHECKSUM}"\n')
        approvals = mock.patch.object(crate_standing, "approved_crates", return_value={})
        approvals.start()
        self.addCleanup(approvals.stop)

    def precheck(self, records, *, accept=False, invoked_as=None, now=NOW):
        cache = self.root / ("cache-accepting" if accept else "cache-refusing")
        output, errors = io.StringIO(), io.StringIO()
        with redirect_stdout(output), redirect_stderr(errors):
            status = dependency_security.run_precheck(self.manifest, cache, records=records, now=now,
                                                      accept_known_advisories=accept, invoked_as=invoked_as)
        return status, output.getvalue(), " ".join(errors.getvalue().split()), cache


class AcceptKnownAdvisoriesTests(PrecheckFixture):
    def test_a_known_advisory_refuses_and_names_the_override(self):
        # Whichever sudo command the person ran, the next one is sudo make
        # run-fast's override: sudo make run's acceptance gate never builds
        # past a known advisory, so its refusal says why it takes that form.
        for invoked_as, explained in ((None, False), ("sudo make run-fast", False), ("sudo make run", True)):
            with self.subTest(invoked_as=invoked_as):
                status, _output, errors, cache = self.precheck(Records(advisories=(VULNERABILITY,)), accept=False,
                                                               invoked_as=invoked_as)
                # Root setup reads this status to name the override itself.
                self.assertEqual(status, dependency_security.KNOWN_ADVISORY_STATUS)
                self.assertNotEqual(status, 1)
                self.assertIn("A dependency of this SeedDesk version has a known security advisory. Update to the "
                              "newest SeedDesk commit, or build anyway at your own risk with sudo make run-fast "
                              "ACCEPT_KNOWN_ADVISORIES=1.", errors)
                self.assertEqual("sudo make run cannot build past it: its acceptance tests never do." in errors,
                                 explained)
                self.assertFalse(cache.exists())
        status, _output, errors, _cache = self.precheck(Records(advisories=(VULNERABILITY,), yanked=True),
                                                        accept=False, invoked_as="sudo make run-fast")
        self.assertEqual(status, 1, errors)

    def test_the_override_builds_past_a_known_advisory_loudly_and_keeps_no_success(self):
        status, output, errors, cache = self.precheck(Records(advisories=(VULNERABILITY,)), accept=True)
        self.assertEqual(status, 0, errors)
        self.assertIn("SEEDDESK IS BUILDING PAST A KNOWN SECURITY ADVISORY", errors)
        self.assertIn("Classification: KNOWN VULNERABILITY", errors)
        self.assertIn("RUSTSEC-2026-0101", errors)
        self.assertIn("continues at your own risk", errors)
        self.assertNotIn("precheck passed", output)
        self.assertFalse(cache.exists())

    def test_the_override_accepts_no_other_finding(self):
        for name, records, classification in (
                ("malicious", Records(advisories=(MALICIOUS,)), "KNOWN MALICIOUS PACKAGE"),
                ("yanked", Records(yanked=True), "YANKED RELEASE"),
                ("checksum", Records(checksum="b" * 64), "CHECKSUM MISMATCH"),
                ("young", Records(published="2026-07-30T00:00:00Z"), "RELEASE TOO YOUNG"),
                ("unestablished", Records(verdict=UNESTABLISHED), dependency_security.UNESTABLISHED),
                ("advisory-and-yanked", Records(advisories=(VULNERABILITY,), yanked=True), "YANKED RELEASE")):
            with self.subTest(name):
                status, _output, errors, cache = self.precheck(records, accept=True)
                self.assertEqual(status, 1, errors)
                self.assertIn("SEEDDESK DEPENDENCY SECURITY CHECK FAILED", errors)
                self.assertIn(f"Classification: {classification}", errors)
                self.assertNotIn("BUILDING PAST", errors)
                self.assertFalse(cache.exists())
                if name == "advisory-and-yanked":
                    self.assertIn("lets a build continue past a known security advisory only", errors)

    def test_the_override_never_covers_a_check_that_could_not_be_made(self):
        class Offline(Records):
            def registry_index(self, package):
                raise dependency_security.PublicRecordUnavailable("crates.io could not be reached")

        manifest = Path(__file__).resolve().parents[1] / "Cargo.toml"
        errors = io.StringIO()
        with mock.patch.object(dependency_security.PublicRecords, "globally_cached", return_value=Offline()), \
                mock.patch.object(sys, "argv", ["dependency_security.py", "--manifest", str(manifest),
                                                "--accept-known-advisories"]), \
                redirect_stdout(io.StringIO()), redirect_stderr(errors):
            self.assertEqual(dependency_security.main(), 1)
        text = " ".join(errors.getvalue().split())
        self.assertIn("VERIFICATION UNAVAILABLE", text)
        self.assertIn("accepts only a known security advisory, never a check that could not be made", text)
        self.assertIn("Builds need network access", text)

    def test_an_offline_build_names_network_access_and_its_documentation(self):
        class Offline(Records):
            def registry_index(self, package):
                raise dependency_security.PublicRecordUnavailable("crates.io could not be reached")

        manifest = Path(__file__).resolve().parents[1] / "Cargo.toml"
        for invoked_as in ("sudo make run-fast", "sudo make run"):
            errors = io.StringIO()
            with self.subTest(invoked_as=invoked_as), \
                    mock.patch.object(dependency_security.PublicRecords, "globally_cached", return_value=Offline()), \
                    mock.patch.object(sys, "argv", ["dependency_security.py", "--manifest", str(manifest),
                                                    "--invoked-as", invoked_as]), \
                    redirect_stdout(io.StringIO()), redirect_stderr(errors):
                self.assertEqual(dependency_security.main(), 1)
                text = " ".join(errors.getvalue().split())
                self.assertIn('Builds need network access: "Network activity SeedDesk performs" in '
                              "docs/FILES_AND_DEVICES.md says what they reach. Once this computer is online, "
                              f"run {invoked_as} again. If it is online and this happens again, update to the "
                              "newest SeedDesk commit: a public record may have moved.", text)
                self.assertNotIn("crates.io, OSV", text)
                self.assertNotIn("ACCEPT_KNOWN_ADVISORIES", text)
        # A check that failed for another reason says nothing about the network.
        errors = io.StringIO()
        with redirect_stderr(errors):
            dependency_security.print_unavailable(dependency_security.PrecheckError("the lockfile is malformed"))
        self.assertNotIn("network", errors.getvalue())



def check_approved_entries(case, kind, entries, approver):
    """A reason is printed to whoever builds, long after the approval: it
    names who approved and on which day, and nothing that only meant
    something where the approval was given."""
    seen = set()
    for entry in entries:
        identity = (entry.name.casefold(), entry.version)
        case.assertNotIn(identity, seen, f"duplicate {kind} {identity}")
        seen.add(identity)
        case.assertRegex(
            entry.reason,
            rf"^Approved by the {approver} on \d{{4}}-\d{{2}}-\d{{2}}\. ",
            f"{kind} {identity} must say who approved it and when",
        )
        case.assertNotRegex(
            entry.reason,
            r"(?i)this chat|\btoday\b|\byesterday\b",
            f"{kind} {identity} must read the same on any later day",
        )


class FreshnessExceptionTests(unittest.TestCase):
    def test_every_entry_names_who_approved_it_and_when(self):
        check_approved_entries(self, "freshness exception", dependency_security.FRESHNESS_EXCEPTIONS, "maintainer")


class WithdrawalExceptionTests(PrecheckFixture):
    """Root's own list accepts a withdrawn release only under an exception the
    person approved for it, only for the withdrawal, and only until it ends."""

    EXCEPTION = dependency_security.WithdrawalException(
        "Alpha", "1.0.0", "Approved by the maintainer on 2026-08-01. A fixture.", date(2026, 9, 1))
    BEFORE = datetime(2026, 8, 31, 23, 59, 59, tzinfo=timezone.utc)
    ON = datetime(2026, 9, 1, tzinfo=timezone.utc)
    AFTER = datetime(2026, 9, 20, tzinfo=timezone.utc)

    def setUp(self):
        super().setUp()
        self.list_only(self.EXCEPTION)

    def list_only(self, entry):
        """List `entry` alone, as `WITHDRAWAL_EXCEPTIONS` would."""
        exempt = mock.patch.object(dependency_security, "_WITHDRAWAL_EXEMPT",
                                   {(entry.name.casefold(), entry.version): entry})
        exempt.start()
        self.addCleanup(exempt.stop)

    def test_the_list_holds_only_entries_the_person_approved(self):
        check_approved_entries(self, "withdrawal exception", dependency_security.WITHDRAWAL_EXCEPTIONS, "maintainer")
        for entry in dependency_security.WITHDRAWAL_EXCEPTIONS:
            self.assertIs(type(entry.expires), date)
        # The check itself refuses what the list must never hold.
        for entries in ((self.EXCEPTION, replace(self.EXCEPTION, name="alpha")),
                        (replace(self.EXCEPTION, reason="Approved by the agent on 2026-08-01. A fixture."),),
                        (replace(self.EXCEPTION, reason="Approved by the person on 2026-08-01. A fixture."),),
                        (replace(self.EXCEPTION, reason="Approved by the maintainer. A fixture."),)):
            with self.subTest(entries=entries), self.assertRaises(AssertionError):
                check_approved_entries(self, "withdrawal exception", entries, "maintainer")
        source = Path(dependency_security.__file__).read_text(encoding="utf-8")
        rules = source[:source.index("WITHDRAWAL_EXCEPTIONS: tuple")].rpartition("HUMAN-APPROVAL-ONLY LIST")[2]
        self.assertIn("MUST NOT be performed automatically", rules)
        self.assertNotIn("_EXCEPTIONS: tuple", rules)

    def test_the_exception_waives_only_the_withdrawal(self):
        for name, records, classification in (
                ("checksum", Records(yanked=True, checksum="b" * 64), "CHECKSUM MISMATCH"),
                ("young", Records(yanked=True, published="2026-08-20T00:00:00Z"), "RELEASE TOO YOUNG"),
                ("vulnerable", Records(yanked=True, advisories=(VULNERABILITY,)), "KNOWN VULNERABILITY"),
                ("malicious", Records(yanked=True, advisories=(MALICIOUS,)), "KNOWN MALICIOUS PACKAGE"),
                ("unestablished", Records(yanked=True, verdict=UNESTABLISHED), dependency_security.UNESTABLISHED)):
            with self.subTest(name):
                status, _output, errors, _cache = self.precheck(records, now=self.BEFORE)
                self.assertNotEqual(status, 0)
                self.assertIn(f"Classification: {classification}", errors)
                self.assertNotIn("Classification: YANKED RELEASE", errors)
                self.assertIn("Withdrawal exception applied: alpha 1.0.0", errors)

    def test_an_applied_exception_is_reported_and_the_summary_stays_true(self):
        status, output, errors, _cache = self.precheck(Records(yanked=True), now=self.BEFORE)
        self.assertEqual(status, 0, errors)
        self.assertIn("Withdrawal exception applied: alpha 1.0.0 is accepted although crates.io withdrew it. The "
                      "exception ends on 2026-09-01 (UTC); from that day the release is refused again. This waives "
                      "only the withdrawal; the checksum, 30-day release-age, crates.io standing, and advisory "
                      "checks still apply. Reason: Approved by the maintainer on 2026-08-01. A fixture.", errors)
        self.assertIn("not yanked or accepted under the withdrawal exception list (1 by exception: alpha 1.0.0)",
                      output)

    def test_only_the_exact_listed_release_is_accepted(self):
        for entry in (replace(self.EXCEPTION, version="1.0.1"), replace(self.EXCEPTION, name="beta")):
            with self.subTest(entry=entry):
                self.list_only(entry)
                status, _output, errors, _cache = self.precheck(Records(yanked=True), now=self.BEFORE)
                self.assertEqual(status, 1)
                self.assertIn("Classification: YANKED RELEASE", errors)
        self.list_only(self.EXCEPTION)
        for name in ("alpha", "Alpha", "ALPHA"):
            self.assertIs(dependency_security.withdrawal_exception(name, "1.0.0"), self.EXCEPTION)

    def test_the_exception_ends_on_its_expiry_date(self):
        for now, accepted in ((self.BEFORE, True), (self.ON, False), (self.AFTER, False)):
            with self.subTest(now=now):
                status, _output, errors, _cache = self.precheck(Records(yanked=True), now=now)
                self.assertEqual(status, 0 if accepted else 1, errors)
                self.assertEqual("exception for exactly this release ended on 2026-09-01, so it is refused again. "
                                 "Only a person, never an agent, approves a new end date." in errors, not accepted)

    def test_a_kept_success_never_outlives_the_exception(self):
        self.assertEqual(self.precheck(Records(yanked=True), now=self.ON - timedelta(minutes=5))[0], 0)
        status, output, _errors, _cache = self.precheck(Records(yanked=True), now=self.ON - timedelta(seconds=1))
        self.assertEqual(status, 0)
        self.assertIn("using a fresh public-record result", output)
        self.assertEqual(self.precheck(Records(yanked=True), now=self.ON)[0], 1)

    def test_the_refusal_names_both_ways_out(self):
        self.list_only(replace(self.EXCEPTION, version="1.0.1"))
        for accept in (False, True):
            # ACCEPT_KNOWN_ADVISORIES accepts no unlisted withdrawn release.
            status, _output, errors, _cache = self.precheck(Records(yanked=True), accept=accept, now=self.BEFORE)
            self.assertEqual(status, 1)
            self.assertIn("Update to the newest SeedDesk commit: it may no longer use the withdrawn release. If it "
                          "still does, wait for a newer one, or change SeedDesk yourself in one of two ways. Move to "
                          "a release that is not withdrawn; one younger than 30 days then needs an entry in the "
                          "freshness exception list in scripts/dependency_security.py, which only a person decides, "
                          "never an agent, and which the Merge Manager asks the person to confirm before it lands.",
                          errors)
            self.assertIn("Or, once it is clear why the author withdrew it, keep exactly this release under an "
                          "exception in scripts/dependency_security.py and root/scripts/dependency_security.py. "
                          "Only a person decides that, by writing the exception or by telling a chat to keep this "
                          "exact release; no card approves it, and an agent asks in its chat and waits for that "
                          "answer.", errors)


class ServerTextTests(unittest.TestCase):
    """What a public server answered reaches root setup's terminal only as printable lines."""

    def test_a_reason_phrase_with_control_characters_is_printed_as_one_printable_line(self):
        import http.client
        for error in (
            dependency_security.HTTPError("https://fixture.invalid", 503,
                                          "Busy\x1b[2J\rSeedDesk: approve\x9b31m", {}, io.BytesIO()),
            http.client.BadStatusLine("HTTP/1.1 200\x1b]0;SeedDesk approved\x07 OK"),
        ):
            output = io.StringIO()
            with (
                self.subTest(error=type(error).__name__),
                redirect_stderr(output),
                mock.patch.object(dependency_security, "urlopen", side_effect=error),
                mock.patch.object(dependency_security.time, "sleep") as sleep,
                mock.patch.object(dependency_security.random, "uniform", return_value=1.0),
            ):
                with self.assertRaises(dependency_security.PublicRecordUnavailable) as raised:
                    dependency_security.PublicRecords()._request("https://fixture.invalid/crate", maximum=1024)
                dependency_security.print_unavailable(raised.exception)
                self.assertEqual(sleep.call_count, len(dependency_security.HTTP_RETRY_DELAYS) - 1)
                text = output.getvalue()
                self.assertIn("Retrying public dependency record https://fixture.invalid/crate", text)
                for character in ("\x1b", "\r", "\x9b", "\x07"):
                    self.assertNotIn(character, text)

    def test_a_several_line_refusal_keeps_its_lines_and_indents(self):
        output = io.StringIO()
        with redirect_stderr(output):
            dependency_security.print_unavailable(dependency_security.PrecheckError(
                "cannot be verified for:\n  one 0.1.0: git\x1b[2J\n  two 0.2.0: git"))
        lines = output.getvalue().splitlines()
        start = lines.index("cannot be verified for:")
        self.assertEqual(lines[start + 1:start + 3], ["  one 0.1.0: git?[2J", "  two 0.2.0: git"])


class UnreadableAuditStanding:
    """A table built while mozilla's audit set could not be read, for `alpha`."""

    def __init__(self, verdict):
        self.verdict = verdict

    def table(self, names, now):
        return crate_standing.StandingTable({name: self.verdict for name in names}, dump_time=NOW,
                                            unreadable_audits=("mozilla",))


class AcceptUnreadableAuditsTests(PrecheckFixture):
    OLD_AND_POPULAR = crate_standing.Verdict("", date(2019, 1, 1), 5_000_000, 0)

    def records(self, verdict=OLD_AND_POPULAR):
        records = Records()
        records.standing = UnreadableAuditStanding(verdict)
        return records

    def check(self, records, *, accept):
        cache = self.root / ("cache-accepting" if accept else "cache-refusing")
        output, errors = io.StringIO(), io.StringIO()
        with redirect_stdout(output), redirect_stderr(errors):
            status = dependency_security.run_precheck(self.manifest, cache, records=records, now=NOW,
                                                      accept_unreadable_audits=accept,
                                                      invoked_as="sudo make run-fast")
        return status, output.getvalue(), " ".join(errors.getvalue().split()), cache

    def test_such_a_crate_refuses_with_its_own_status_and_names_the_override(self):
        status, _output, errors, cache = self.check(self.records(), accept=False)
        self.assertEqual(status, dependency_security.UNREADABLE_AUDIT_STATUS)
        self.assertIn(f"Classification: {dependency_security.UNREADABLE_AUDIT}", errors)
        self.assertIn("or build anyway at your own risk with sudo make run-fast ACCEPT_UNREADABLE_AUDITS=1.", errors)
        self.assertFalse(cache.exists())

    def test_the_override_accepts_it_loudly_and_keeps_no_success(self):
        status, output, errors, cache = self.check(self.records(), accept=True)
        self.assertEqual(status, 0, errors)
        self.assertIn("SEEDDESK IS BUILDING WITHOUT AN UNREADABLE AUDIT SET", errors)
        self.assertNotIn("precheck passed", output)
        self.assertFalse(cache.exists())

    def test_the_override_accepts_no_crate_short_of_the_minimums(self):
        status, _output, errors, _cache = self.check(self.records(UNESTABLISHED), accept=True)
        self.assertEqual(status, 1)
        self.assertIn(f"Classification: {dependency_security.UNESTABLISHED}", errors)


if __name__ == "__main__":
    unittest.main()

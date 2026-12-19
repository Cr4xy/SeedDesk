"""
Tests `scripts/durable_download_check.py` (`make tree-check`): digests don't prevent link rot when
Arch (~3 months) or Fedora (EOL) drop old trees.
Requires declared durable sources, paired archive fallbacks, or explicit "rolling by design" / "not
downloaded" annotations.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin, UnreadableFileContractMixin
import durable_download_check  # noqa: E402
from durable_download_check import ARCHIVED, DURABLE, RULE, addresses  # noqa: E402

PATH = "tests/vm/vm_acceptance/example_guest.py"


class TheCheckerFindsDownloadsFromSourcesThatDeleteFiles(
    TreeCheckContractMixin, ScannedPathsContractMixin, UnreadableFileContractMixin, unittest.TestCase
):
    check_module = durable_download_check
    default_path = PATH
    unreadable_samples = (b"def f(:\n    URL = 'https://geo.mirror.pkgbuild.com'\n",)
    scanned_cases = [(
        ["tests/vm/vm_acceptance/fedora_guest.py", "tools/fresh-install/guest_profiles.py",
         "tools/fresh-install/test_fedora.py", "scripts/xwayland_server.py",
         "root/scripts/crate_standing.py", "scripts/durable_download_check.py",
         "tests/vm/test_fedora_guest_recipe.py", "docs/agents/reference/NETWORK_ACTIVITY.md"],
        ["root/scripts/crate_standing.py", "scripts/xwayland_server.py",
         "tests/vm/vm_acceptance/fedora_guest.py", "tools/fresh-install/guest_profiles.py"],
    )]

    def test_an_address_on_an_undeclared_source_is_refused(self):
        # The Arch cloud image's mirror, which keeps six releases.
        self.assertEqual(self.found('''
            IMAGE_URL = 'https://geo.mirror.pkgbuild.com/images/v20261001.604814/Arch-Linux-x86_64-cloudimg.qcow2'
        '''), ["https://geo.mirror.pkgbuild.com/images/v20261001.604814/Arch-Linux-x86_64-cloudimg.qcow2 is not on a "
               "source declared to keep its files"])

    def test_an_address_on_a_durable_source_is_accepted_with_or_without_its_slash(self):
        self.assertEqual(self.found('''
            ORIGIN = 'https://archive.archlinux.org'
            ISO = f"https://archive.archlinux.org/iso/{DATE}/archlinux-{DATE}-x86_64.iso"
            SOURCE = "https://xorg.freedesktop.org/archive/individual/lib/libxcvt-0.1.3.tar.xz"
        '''), [])

    def test_an_emptied_tree_needs_its_archive_address_in_the_same_file(self):
        primary = "https://dl.fedoraproject.org/pub/fedora/linux/releases/44/Everything/x86_64/os"
        archive = "https://dl.fedoraproject.org/pub/archive/fedora/linux/releases/44/Everything/x86_64/os"
        [refused] = self.found(f'''
            RELEASE = "{primary}"
        ''')
        self.assertIn("empties after moving the files to https://dl.fedoraproject.org/pub/archive/fedora/linux/",
                      refused)
        self.assertIn(f"pins no archive address {archive} to try after it", refused)
        self.assertEqual(self.found(f'''
            RELEASE = "{primary}"
            RELEASE_ARCHIVE = "{archive}"
        '''), [])
        # Another file's archive address, or one for another path, is no fallback for this pin.
        self.assertEqual(len(self.found(f'''
            RELEASE = "{primary}"
            OTHER = "{archive}/repodata"
        ''')), 1)

    def test_a_declaration_with_a_reason_accepts_the_address_on_its_line_above_or_its_statement(self):
        self.assertEqual(self.found('''
            INDEX = "https://index.crates.io"  # rolling by design: the live crate index
            # rolling by design: a live service
            # that answers with today's advisories.
            OSV = "https://api.osv.dev/v1/querybatch"
            #: not downloaded: links shown to people.
            LINKS = {
                "nvd": "https://nvd.nist.gov/vuln/detail",
                "osv": "https://osv.dev/vulnerability",
            }
            ORIGINS = Origins(
                release="https://archive.archlinux.org/repos",
                # rolling by design: only a later attempt behind the archive.
                mirror="https://geo.mirror.pkgbuild.com",
            )
        '''), [])

    def test_a_declaration_needs_a_reason_and_reaches_no_further_than_its_statement(self):
        found = self.found('''
            # rolling by design:
            FEED = "https://example-feed.org/today.json"
            # rolling by design: the live index.
            INDEX = "https://index.crates.io"

            MIRROR = "https://geo.mirror.pkgbuild.com"
        ''')
        self.assertEqual(found, ["https://example-feed.org/today.json is not on a source declared to keep its files",
                                 "https://geo.mirror.pkgbuild.com is not on a source declared to keep its files"])

    def test_a_declaration_covering_no_address_that_needs_one_is_refused(self):
        self.assertEqual(self.found('''
            # rolling by design: but the archive keeps it.
            ORIGIN = "https://archive.archlinux.org"
            # not downloaded: nothing here at all.
            COUNT = 3
        '''), ["this declaration covers no address that needs one; remove it"] * 2)

    def test_prose_local_addresses_and_other_schemes_are_not_downloads(self):
        self.assertEqual(self.found('''
            """Fetched from https://geo.mirror.pkgbuild.com once, by hand."""
            # https://geo.mirror.pkgbuild.com/images/ is where it came from.
            def store():
                """See https://example-feed.org/today.json."""
                return f"http://{GUEST_ADDRESS}/arch/{key}", "http://10.0.2.100/x", "https://127.0.0.1:8443/dav/"
            SOURCE = "registry+https://github.com/rust-lang/crates.io-index"
            SPARSE = "sparse+https://index.crates.io/"
            PLACEHOLDER = "https://seeddesk.invalid/app-api/"
            LOCAL = "http://localhost:8080/"
        '''), [])

    def test_an_address_inside_a_longer_text_is_read(self):
        # A kickstart's package source sits inside the text written to the installer.
        self.assertEqual(self.found('''
            KICKSTART = f"""
            url --mirrorlist=https://mirrors.example-distribution.org/list?release={RELEASE}
            """
        '''), ["https://mirrors.example-distribution.org/list?release={} is not on a source declared to keep its "
               "files"])
        self.assertEqual(addresses("url --metalink=https://mirrors.fedoraproject.org/metalink?repo=fedora-44&arch=x86_64"),
                         ["https://mirrors.fedoraproject.org/metalink?repo=fedora-44&arch=x86_64"])

    def test_the_refusal_says_what_to_do(self):
        for words in ("DURABLE", "ARCHIVED", "# rolling by design: <reason>", "# not downloaded: <reason>",
                      "VM_GUEST_RECIPES.md"):
            self.assertIn(words, RULE)

    def test_every_declared_source_says_why_and_every_archive_is_itself_durable(self):
        self.assertTrue(all(prefix.startswith("https://") and reason.strip() for prefix, reason in DURABLE.items()))
        self.assertTrue(all(any(archive.startswith(prefix) for prefix in DURABLE) for archive in ARCHIVED.values()))


if __name__ == "__main__":
    unittest.main()

"""Harness regressions against stale/partial/false network-share evidence."""
from copy import deepcopy
import unittest

from vm_acceptance.network_shares_fixtures import ShareFile
from vm_acceptance.network_shares_oracles import (
    complete_enumeration, directory_entries, exact_download, projected_bridge,
    terminal_result, unchanged_sources,
)
from vm_acceptance.network_shares_servers import dataset, expected_tree
from vm_acceptance.operation import StaleObservation


ALLOCATION = "a" * 32
SCOPE = {"allocation": ALLOCATION, "session": "session-1", "request": "request-1",
         "location": "b" * 32, "attempt": "attempt-1", "uri": "smb://127.0.0.1/protected",
         "owner": "owner-1", "epoch": "epoch-1", "bridge": "bridge-1",
         "path": "/projected/actual-root", "app": "app-birth-1"}


def success(**fields):
    return {"scope": deepcopy(SCOPE), "phase": "completed", "complete": True, **fields}


def enumerated():
    tree = expected_tree(ALLOCATION, "smb")
    return success(directories={path: [[name, kind] for name, kind in directory_entries(tree, path)]
        for path, node in tree.items() if node["kind"] == "directory"})


class NetworkEvidenceContracts(unittest.TestCase):
    def test_an_empty_folder_needs_positive_complete_evidence(self):
        value = enumerated()
        self.assertEqual(value["directories"]["empty"], [])
        self.assertTrue(complete_enumeration(value, SCOPE, ALLOCATION, "smb"))
        del value["directories"]["empty"]
        with self.assertRaises(AssertionError):
            complete_enumeration(value, SCOPE, ALLOCATION, "smb")

    def test_a_partial_failed_or_cancelled_enumeration_cannot_prove_an_empty_tree(self):
        self.assertFalse(complete_enumeration({"scope": SCOPE, "phase": "pending"}, SCOPE, ALLOCATION, "smb"))
        for fields in ({"phase": "completed", "complete": False}, {"phase": "failed"}, {"phase": "cancelled"}):
            value = enumerated()
            value.update(fields)
            with self.subTest(fields=fields), self.assertRaises(AssertionError):
                complete_enumeration(value, SCOPE, ALLOCATION, "smb")

    def test_duplicates_missing_binary_files_and_wrong_entry_types_are_rejected(self):
        for change in ("duplicate", "missing", "type", "extra"):
            value = enumerated()
            if change == "duplicate":
                value["directories"]["folder"].append(value["directories"]["folder"][0])
            elif change == "missing":
                value["directories"]["folder"] = [item for item in value["directories"]["folder"]
                                                    if item[0] != "bytes.bin"]
            elif change == "type":
                value["directories"]["folder"][0][1] = "directory"
            else:
                value["directories"][""].append(["ambient.txt", "file"])
            with self.subTest(change=change), self.assertRaises(AssertionError):
                complete_enumeration(value, SCOPE, ALLOCATION, "smb")

    def test_old_allocations_attempts_epochs_app_births_or_paths_never_match(self):
        for key in SCOPE:
            value = enumerated()
            value["scope"][key] = "foreign"
            with self.subTest(key=key), self.assertRaises(StaleObservation):
                complete_enumeration(value, SCOPE, ALLOCATION, "smb")

    def test_selected_file_downloads_need_exact_bytes_and_native_terminal_completion(self):
        for selected in ShareFile:
            tree = {"": {"kind": "directory"}, selected.filename: {
                "kind": "file", "hex": dataset(ALLOCATION, "smb")[selected.value].hex()}}
            value = success(tree=tree, native_pull_complete=True)
            self.assertTrue(exact_download(value, SCOPE, ALLOCATION, "smb", selected))
            for broken in ("absent", "changed", "native-incomplete", "extra"):
                candidate = deepcopy(value)
                if broken == "absent":
                    del candidate["tree"][selected.filename]
                elif broken == "changed":
                    candidate["tree"][selected.filename]["hex"] += "00"
                elif broken == "native-incomplete":
                    candidate["native_pull_complete"] = False
                else:
                    candidate["tree"]["stale.txt"] = {"kind": "file", "hex": ""}
                with self.subTest(file=selected, broken=broken), self.assertRaises(AssertionError):
                    exact_download(candidate, SCOPE, ALLOCATION, "smb", selected)

    def test_a_zero_byte_file_is_a_real_destination_not_an_absent_transfer(self):
        value = success(tree={"": {"kind": "directory"}, "zero.bin": {"kind": "file", "hex": ""}},
                        native_pull_complete=True)
        self.assertTrue(exact_download(value, SCOPE, ALLOCATION, "smb", ShareFile.ZERO))
        value["tree"] = {"": {"kind": "directory"}}
        with self.assertRaises(AssertionError):
            exact_download(value, SCOPE, ALLOCATION, "smb", ShareFile.ZERO)

    def test_the_bridge_requires_every_exact_read_and_the_whole_writable_bridge(self):
        tree = expected_tree(ALLOCATION, "smb")
        value = success(tree=tree, bridge_complete=True, bridge_writable=True)
        self.assertTrue(projected_bridge(value, SCOPE, ALLOCATION, "smb"))
        for broken in ("partial", "read-only", "old-bytes"):
            candidate = deepcopy(value)
            if broken == "partial":
                candidate["bridge_complete"] = False
            elif broken == "read-only":
                candidate["bridge_writable"] = False
            else:
                candidate["tree"]["note.txt"]["hex"] = ""
            with self.subTest(broken=broken), self.assertRaises(AssertionError):
                projected_bridge(candidate, SCOPE, ALLOCATION, "smb")

    def test_cancel_requires_positive_terminal_and_absence_not_a_racing_failure(self):
        value = {"scope": SCOPE, "phase": "cancelled", "result": "cancelled", "terminal": True,
                 "mount_absent": True, "challenge_absent": True}
        self.assertTrue(terminal_result(value, SCOPE, "cancelled"))
        self.assertFalse(terminal_result({"scope": SCOPE, "phase": "pending"}, SCOPE, "cancelled"))
        for fields in ({"terminal": False}, {"phase": "failed"}, {"mount_absent": False},
                       {"challenge_absent": False}, {"result": "disconnected"}):
            with self.subTest(fields=fields), self.assertRaises(AssertionError):
                terminal_result({**value, **fields}, SCOPE, "cancelled")

    def test_certificate_refusal_requires_the_native_tls_domain_and_bad_certificate_code(self):
        value = {"scope": SCOPE, "phase": "failed", "result": "certificate-refused", "terminal": True,
                 "mount_absent": True, "challenge_absent": True,
                 "native_error": {"domain": "g-tls-error-quark", "code": 2}}
        self.assertTrue(terminal_result(value, SCOPE, "certificate-refused"))
        for native in (None, {"domain": "g-io-error-quark", "code": 2},
                       {"domain": "g-tls-error-quark", "code": 1},
                       {"domain": "g-tls-error-quark", "code": True}, "bad certificate"):
            with self.subTest(native=native), self.assertRaises(AssertionError):
                terminal_result({**value, "native_error": native}, SCOPE, "certificate-refused")

    def test_source_preservation_includes_every_directory_exact_byte_and_protocol(self):
        value = {"allocation": ALLOCATION, "trees": {kind: expected_tree(ALLOCATION, kind) for kind in ("smb", "dav")}}
        self.assertTrue(unchanged_sources(value, ALLOCATION))
        for change in ("foreign", "removed", "modified", "added"):
            candidate = deepcopy(value)
            if change == "foreign":
                candidate["allocation"] = "b" * 32
            elif change == "removed":
                del candidate["trees"]["dav"]["empty"]
            elif change == "modified":
                candidate["trees"]["smb"]["folder/bytes.bin"]["hex"] = ""
            else:
                candidate["trees"]["dav"]["upload.txt"] = {"kind": "file", "hex": ""}
            with self.subTest(change=change), self.assertRaises(AssertionError):
                unchanged_sources(candidate, ALLOCATION)


if __name__ == "__main__":
    unittest.main()

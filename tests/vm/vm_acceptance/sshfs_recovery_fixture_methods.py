from __future__ import annotations
import json
import shlex
import uuid
from .fixture_backend import complete_probe_terminal
from .operation import StaleObservation, operation_scope
from .operation_executor import Press
from .sshfs_fixtures import (
    OPEN_TERMINAL_CONTROL, PRIMARY_PORT, SshfsConnection, SshfsFault, SshfsNamespaceCheck,
)
from .sshfs_source import LARGE_BYTES, connection_of
from .sshfs_sftp import hidden_partial, same_receipt
from .ui_outcomes import ControlRef, NewApplication, ReceiverObservation, ReceiverRef, WindowRef
import atomic_file

HANDLE_HOLDER = r'''
import json, os, pathlib, pwd, runpy, sys
root, path = pathlib.Path(sys.argv[1]), sys.argv[2]
terminal = json.loads(sys.argv[3])
api = runpy.run_path(str(root / 'sftp-relay.py'))
api['enter_namespace'](terminal)
account = pwd.getpwnam('seedtest')
os.initgroups(account.pw_name, account.pw_gid)
os.setgid(account.pw_gid)
os.setuid(account.pw_uid)
# This potentially blocking real FUSE open is already within retained custody.
api['hold_handle'](root, path, publish)
'''

class SshfsRecoveryFixtureMethods:

    def open_terminal_here(self, window, control, connection, *, deadline):
        instance = self._window(window, deadline)
        if (type(control) is not ControlRef or control.selector.control_id != OPEN_TERMINAL_CONTROL
                or control.selector.window != instance.window
                or control.selector.application != instance.application):
            raise TypeError("the terminal launch requires the owned panel's own terminal control")
        if type(connection) is not SshfsConnection or connection.local_path is None:
            raise TypeError("the terminal launch requires a mounted saved location")
        with operation_scope(deadline, guest=self._guest) as bound:
            with self._bridge.terminal_entry(deadline=bound) as launch:
                # Open terminal here is a launch at File Explorer's request: it
                # gets the keyboard only if its window arrives within
                # FOREGROUND_LAUNCH_MICROS (foreground.rs), so it is given here.
                result = self._executor.perform(Press(control), NewApplication("seedterm"), deadline=bound)
                if len(result.evidence.windows) != 1:
                    raise RuntimeError("Open terminal here did not retain its one canonical window")
                terminal = WindowRef(self._bridge.give_keyboard(result.evidence.windows[0], bound))
                launch.attach(terminal, deadline=bound)
            self.retain_window(terminal, deadline=bound)
            return terminal

    def terminal_holds_directory(self, terminal, connection, *, deadline):
        source = self._live()
        instance = self._window(terminal, deadline)
        if instance.application != "seedterm":
            raise TypeError("the working-directory receipt belongs to an owned terminal")
        if type(connection) is not SshfsConnection or connection.local_path is None:
            raise TypeError("the working directory must be a mounted saved location")
        root = self._session.root
        with operation_scope(deadline, guest=self._guest) as bound:
            marker = root + "/busy.pid"
            self._bridge.submit_terminal(
                terminal, "pwd > " + shlex.quote(root + "/terminal-here-path") + "; echo $$ > "
                + shlex.quote(marker), marker, deadline=bound)
            pwd = source.read_files({"pwd": root + "/terminal-here-path"}, bound)["nodes"]["pwd"]
            if pwd["kind"] != "file" or (pwd["data"] or "").strip() != connection.local_path:
                raise RuntimeError("Open terminal here used a different working directory")

    def mount_replaced(self, location_id, connection, *, deadline):
        if location_id not in self._mounts:
            raise RuntimeError("the location's mount was never bound")
        view = self._mounted_view(location_id, deadline)
        identity = view.get("mount_identity")
        # Linux may reuse mountinfo IDs after unmount, so this alone never
        # proves replacement; the refused dead read and the new helper do.
        if identity is None or view.get("local_path") != connection.local_path:
            raise RuntimeError("stale recovery lost the stable path or mount ownership")
        self._mounts[location_id] = identity
        return connection_of(view)

    def kill_helper(self, location_id, *, deadline):
        self._live()
        if location_id in self._killed_helpers:
            raise RuntimeError("a helper kill cannot be replayed after dispatch")
        self._killed_helpers[location_id] = None
        found = self._helpers(location_id, deadline, kill=True)
        if len(found) != 1:
            raise RuntimeError(f"expected exactly one SSHFS helper for the location, found {found}")
        self._killed_helpers[location_id] = found[0]
        with operation_scope(deadline, guest=self._guest) as bound:
            self._await_retired(found[0], bound)

    def assert_new_helper(self, location_id, *, deadline):
        self._live()
        killed = self._killed_helpers.get(location_id)
        if killed is None:
            raise RuntimeError("no helper of this location was ended by the fixture")
        found = self._helpers(location_id, deadline)
        if len(found) != 1 or found[0] == killed:
            raise RuntimeError(f"stale recovery did not start one new SSHFS helper: {found}")

    def prepare_transfer(self, session, *, deadline):
        self.require_session(session)
        with operation_scope(deadline, guest=self._guest):
            self._guest.ssh(f"mkdir -p {session.large_source}; truncate -s {LARGE_BYTES} {session.large_source}/large.bin")

    def _relay(self, mode, *arguments):
        session = self._session
        command = "python3 " + shlex.quote(session.root + "/sftp-relay.py")
        command += " " + mode + " " + shlex.quote(session.root)
        command += "".join(" " + shlex.quote(str(value)) for value in arguments)
        return self._guest.ssh(command)

    def _json_file(self, path, deadline):
        node = self._source.read_files({"record": path}, deadline)["nodes"]["record"]
        if node["kind"] == "missing":
            return None
        if node["kind"] != "file" or node["data"] is None:
            raise RuntimeError("the SSHFS process did not publish a bounded record")
        return json.loads(node["data"])

    def hold_remote_handle(self, connection, *, deadline):
        self._live()
        if type(connection) is not SshfsConnection or connection.local_path is None:
            raise TypeError("a held handle needs the saved location's mount path")
        if self._handle is not None or self._early is None:
            raise RuntimeError("a remote handle requires one retained early namespace and no existing holder")
        root = self._session.root
        with operation_scope(deadline, guest=self._guest) as bound:
            self._guest.ssh(f"rm -f {root}/handle-read {root}/handle-result.json")
            path = connection.local_path + "/note"
            terminal = {"pid": self._early[0], "birth": self._early[1]}
            owner = self._new_process(HANDLE_HOLDER, (root, path, json.dumps(terminal)))
            self._processes.append(owner)
            self._handle = {"process": owner, "path": path, "released": False}
            owner.start(deadline=bound)
            if owner.read(deadline=bound) != {"opened": path}:
                raise RuntimeError("the owned holder did not open the exact remote file")
            owner.acknowledge(deadline=bound)

    def release_remote_handle(self, session, *, deadline):
        self.require_session(session)
        root = session.root
        if self._handle is None or self._handle["released"]:
            raise RuntimeError("no unreleased remote handle is owned")
        with operation_scope(deadline, guest=self._guest) as bound:
            handle = self._handle
            handle["released"] = True
            self._guest.ssh(f"touch {root}/handle-read")
            owner = handle["process"]
            reply = owner.read(deadline=bound)
            if (type(reply) is not dict or set(reply) != {"closed", "result"}
                    or reply["closed"] != handle["path"]
                    or not same_receipt(reply["result"], self._json_file(root + "/handle-result.json", bound))):
                raise RuntimeError("the old handle omitted its exact read and close result")
            complete_probe_terminal(owner, bound, "the closed remote handle did not end", retire=True)
            self._handle = None

    def arm_transfer_fault(self, session, fault, *, deadline):
        self.require_session(session)
        if type(fault) is not SshfsFault:
            raise TypeError("transfer faults use the declared finite fault type")
        root = session.root
        if self._transfer is not None:
            raise RuntimeError("the preceding SSHFS transfer has not retired")
        nonce = uuid.uuid4().hex
        listener = self._servers[PRIMARY_PORT]
        self._transfer = {"allocation": nonce, "fault": fault, "listener": listener,
                          "held": None, "fired": None, "firing": False, "resumed": False}
        with operation_scope(deadline, guest=self._guest) as bound:
            # File Explorer writes the copy as a hidden partial file beside
            # its final name; the relay holds that file's first write-capable OPEN.
            request = {"allocation": nonce, "fault": fault.value, "scope": listener["scope"],
                       "stage": session.projects}
            self._relay("arm", json.dumps(request), bound.remaining)
        reference = ReceiverRef("sshfs-fault", session.allocation + ":" + fault.value + ":" + nonce,
                                nonce, "sshfs-fault-v1", self._token)
        def read(bound):
            self._live()
            if self._transfer is None or self._transfer["allocation"] != nonce:
                raise StaleObservation("this SSHFS transfer fault has retired")
            violation = self._json_file(root + "/transfer-" + nonce + ".violation.json", bound)
            if violation is not None:
                raise RuntimeError("the transfer relay failed before its hold: " + str(violation))
            receipt = self._json_file(root + "/transfer-" + nonce + ".json", bound)
            if receipt is not None and not self._transfer_record(receipt):
                raise RuntimeError("the SFTP hold has invalid receipt fields")
            held = receipt is not None and receipt.get("held") is not None
            if held:
                if (receipt.get("allocation") != nonce or receipt.get("scope") != listener["scope"]
                        or not self._birth_record(receipt.get("owner"))
                        or not self._birth_record(receipt.get("server"))
                        or receipt.get("server_stopped") is not True
                        or receipt.get("forwarded_writes") != 1 or receipt.get("completed_writes") != 1
                        or type(receipt.get("completed_bytes")) is not int or receipt["completed_bytes"] <= 0
                        or receipt.get("closed") is not False
                        or receipt["held"].get("offset") != receipt["completed_bytes"]):
                    raise RuntimeError("the SFTP hold lacks its exact acknowledged first write and stopped server")
                claim = self._json_file(root + "/transfer-" + nonce + ".claim.json", bound)
                expected_claim = {key: receipt[key] for key in ("allocation", "owner", "scope", "open_request")}
                if not same_receipt(claim, expected_claim):
                    raise RuntimeError("the held transfer has another OPEN admission")
                if not hidden_partial(session.projects, receipt["path"]):
                    raise RuntimeError("the SFTP hold names no hidden partial file in the projects folder")
                self._source.partial = receipt["path"]
                self._transfer["held"] = receipt
            return ReceiverObservation(reference, 0, {"held": held})

        self._receivers.register(reference, read)
        self._references.append(reference)
        return reference

    def complete_transfer_fault(self, session, *, deadline):
        """Apply the fault once, after the UI retained its exact copying task."""
        self.require_session(session)
        transfer = self._transfer
        if transfer is None or transfer["held"] is None or transfer["firing"]:
            raise RuntimeError("no newly admitted SFTP hold can complete a fault")
        transfer["firing"] = True
        receipt = transfer["held"]
        with operation_scope(deadline, guest=self._guest) as bound:
            if transfer["fault"] is SshfsFault.KILL:
                owner = transfer["listener"]["process"]
                owner.retire(deadline=bound, force=True)
                killed = owner.forced_retirement
                required = {(identity["pid"], identity["birth"])
                            for identity in (receipt["owner"], receipt["server"])}
                if (owner.retired is not True or killed is None or killed.allocation != owner.allocation
                        or killed.invocation != transfer["listener"]["scope"]["invocation"]
                        or type(killed.members) is not tuple
                        or any(type(pair) is not tuple or len(pair) != 2
                               or not self._birth_record({"pid": pair[0], "birth": pair[1]})
                               for pair in killed.members)
                        or not required.issubset(killed.members)):
                    raise RuntimeError("the KILL did not consume the exact live relay and SFTP server")
                for identity in (transfer["listener"]["listener"], receipt["owner"], receipt["server"]):
                    self._await_retired(identity, bound)
            transfer["fired"] = {"transfer": receipt}

    def resume_transfer_fault(self, session, *, deadline):
        self.require_session(session)
        if self._transfer is None or self._transfer["fault"] is not SshfsFault.STOP or self._transfer["fired"] is None:
            raise RuntimeError("no acknowledged stopped SFTP write can be resumed")
        if self._transfer["resumed"]:
            raise RuntimeError("a transfer resume cannot be replayed")
        self._transfer["resumed"] = True
        with operation_scope(deadline, guest=self._guest):
            self._relay("resume", self._transfer["allocation"])

    def restart_primary_server(self, session, *, deadline):
        self.require_session(session)
        with operation_scope(deadline, guest=self._guest) as bound:
            previous = self._servers[PRIMARY_PORT]
            if not previous["process"].retired:
                raise RuntimeError("the previous listener unit has not retired")
            self._await_retired(previous["listener"], bound)
            self._start_server(session.root, PRIMARY_PORT, bound)

    def remove_partial(self, session, *, deadline):
        """Remove only the held transfer's hidden partial file: a stopped copy already removed it,
        whereas a killed one left it behind.
        """
        source = self.require_session(session)
        if self._transfer is not None:
            raise RuntimeError("a transfer must be fenced before removing its partial file")
        partial = source.partial
        if partial is None or not hidden_partial(session.projects, partial):
            raise RuntimeError("no hidden partial file of the transfer is recorded to remove")
        source.partial = None
        with operation_scope(deadline, guest=self._guest):
            self._guest.ssh("rm -f -- " + shlex.quote(partial))

    def no_replay(self, session, connection, *, deadline):
        """
        Join the admitted producer after observing the App worker's terminal result, then compare
        via a fresh remote read.
        Stopped needs the real CLOSE reply and partial file gone; killed needs fault-pinned
        processes retired and partial matching the acknowledged prefix.
        """
        source = self.require_session(session)
        transfer = self._transfer
        if transfer is None or transfer["fired"] is None:
            raise RuntimeError("no admitted transfer has a terminal fault receipt")
        partial = source.partial
        if partial is None or partial != transfer["fired"]["transfer"]["path"]:
            raise RuntimeError("the admitted transfer recorded no hidden partial file")
        if type(connection) is not SshfsConnection or connection.local_path is None:
            raise TypeError("the transfer fence needs its mounted connection")
        record_path = session.root + "/transfer-" + transfer["allocation"] + ".json"
        with operation_scope(deadline, guest=self._guest) as bound:
            expected = transfer["fired"]["transfer"]

            def require_no_violation():
                violation = self._json_file(session.root + "/transfer-" + transfer["allocation"]
                                            + ".violation.json", bound)
                if violation is not None:
                    raise RuntimeError("the transfer relay recorded a replay or failure: " + str(violation))

            def settled():
                require_no_violation()
                record = self._json_file(record_path, bound)
                if not self._transfer_record(record) or any(not same_receipt(record[key], expected[key])
                                         for key in ("allocation", "owner", "server", "scope", "handle",
                                                     "open_request", "path")):
                    raise RuntimeError("the SFTP terminal record names another transfer or has invalid fields")
                claim = self._json_file(session.root + "/transfer-" + transfer["allocation"]
                                        + ".claim.json", bound)
                if not same_receipt(claim, {key: expected[key] for key in ("allocation", "owner", "scope", "open_request")}):
                    raise RuntimeError("the transfer OPEN admission was replaced")
                if transfer["fault"] is SshfsFault.STOP:
                    if not record["closed"] or record["held"] is not None:
                        return None
                    if (not transfer["resumed"] or record["server_stopped"]
                            or record["forwarded_writes"] != record["completed_writes"]
                            or type(record["close_request"]) is not int
                            or record["completed_bytes"] < expected["held"]["offset"] + expected["held"]["length"]):
                        raise RuntimeError("the SFTP handle closed with unacknowledged writes")
                if (type(record["last_write"]) is not dict
                        or record["last_write"]["offset"] + record["last_write"]["length"] != record["completed_bytes"]):
                    raise RuntimeError("the transfer omitted its final acknowledged suffix")
                return record

            before_ledger = self._await(bound, "the transfer handle's actual CLOSE reply", settled)
            if transfer["fault"] is SshfsFault.KILL:
                if not transfer["listener"]["process"].retired:
                    raise RuntimeError("the killed SSH listener unit is not retired")
                for identity in (transfer["listener"]["listener"], expected["owner"], expected["server"]):
                    self._await_retired(identity, bound)
                if not same_receipt(before_ledger, expected):
                    raise RuntimeError("a killed SFTP producer forwarded its held write")
            command = ("python3 " + shlex.quote(session.root + "/sftp-relay.py") + " digest "
                       + shlex.quote(partial))

            def remote_partial():
                if transfer["fault"] is SshfsFault.STOP:
                    node = source.read_files({"partial": partial}, bound)["nodes"]["partial"]
                    return {"removed": node["kind"] == "missing"}
                return json.loads(self._guest.ssh(command).stdout)

            before = remote_partial()
            if transfer["fault"] is SshfsFault.STOP and not before["removed"]:
                raise RuntimeError("the stopped copy kept its hidden partial file")
            if transfer["fault"] is SshfsFault.KILL:
                if not self._digest_record(before) or not 0 < before["size"] < LARGE_BYTES:
                    raise RuntimeError("the interrupted transfer did not leave a partial destination")
                prefix = ("python3 " + shlex.quote(session.root + "/sftp-relay.py") + " digest "
                          + shlex.quote(session.large_source + "/large.bin") + " " + str(before["size"]))
                if (before_ledger["completed_bytes"] != before["size"]
                        or not same_receipt(json.loads(self._guest.ssh(prefix).stdout), before)):
                    raise RuntimeError("the remote partial bytes differ from the acknowledged source prefix")
            # This crosses the retained terminal's actual mount namespace and
            # the reconnected/continued SSHFS transport, not the backing path.
            self.early_terminal(SshfsNamespaceCheck.READS_NOTE, connection, deadline=bound)
            after = remote_partial()
            after_ledger = self._json_file(record_path, bound)
            require_no_violation()
            if not same_receipt(before, after) or not same_receipt(before_ledger, after_ledger):
                raise RuntimeError("an uncertain copy replayed writes after its producer retired")
            witness = {"fault": transfer["fault"].value, "held": expected,
                       "terminal": before_ledger, "remote_partial": before}
            if transfer["fault"] is SshfsFault.KILL:
                killed = transfer["listener"]["process"].forced_retirement
                witness["kill"] = {"allocation": killed.allocation, "invocation": killed.invocation,
                                   "group": killed.group, "members": sorted(killed.members)}
            atomic_file.write_text(self._guest.work / ("sshfs-transfer-" + transfer["fault"].value + ".json"),
                json.dumps(witness, indent=2) + "\n")
        self._transfer = None

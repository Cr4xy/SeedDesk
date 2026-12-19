from .fixture_backend import await_value as _printing_await
from .interactive import inventory_controls, semantic_ui_inventory
from .operation import StaleObservation
from .semantic_operations import Selector
from .ui_outcomes import ControlRef


def _printing_controls(guest, window, deadline):
    window.instance.check(guest)
    result = inventory_controls(guest, window.instance.application,
                                window=window.instance.window, within_seconds=deadline.remaining)
    if any(getattr(node, "session", None) != window.instance.session for node in result):
        raise StaleObservation("the Printing provider belongs to another desktop session")
    return result


def _labels(nodes):
    return ", ".join(repr(str(node.get("label", ""))[:128]) for node in nodes[:4])


def _printing_fragment(guest, window, text, deadline, *, button=False, control_id=None):
    def read():
        found = [node for node in _printing_controls(guest, window, deadline)
                 if text in node.get("label", "")
                 and (control_id is None or node.get("control_id") == control_id)
                 and (not button or node.get("interaction", {}).get("supports_press") is True)]
        if len(found) > 1:
            raise RuntimeError("the allocated Printers page observation is ambiguous: " + _labels(found))
        return found[0] if found else None
    return _printing_await(deadline, "the Printers page reporting " + repr(text), read)


def _advertised_row(guest, window, transport, endpoint, deadline):
    """
    The Printers page lists one "<name> — <address>" row per advertised transport (so ipp and ipps
    appear as two rows).
    A queue is added at one transport, so match that specific transport row as evidence.
    """
    def read():
        found = []
        for node in _printing_controls(guest, window, deadline):
            address = str(node.get("label", "")).rsplit(" — ", 1)[-1]
            if (node.get("role") == "button"
                    and node.get("interaction", {}).get("supports_press") is True
                    and address.startswith(transport) and address.endswith(endpoint)):
                found.append(node)
        if len(found) > 1:
            raise RuntimeError("the allocated Printers page observation is ambiguous: " + _labels(found))
        return found[0] if found else None
    return _printing_await(deadline, f"the Printers page offering the sink at {transport}…{endpoint}", read)


# GTK's portal print backend asks for its dialog under GTK's own title and
# names the job only in the print call that follows the consent, so the shell
# shows this document title for a toolkit request rather than the job's name.
GTK_DIALOG_TITLE = "Print"


def _dialog_title(client):
    from .printing_fixtures import PrintRequest
    return GTK_DIALOG_TITLE if client.request is PrintRequest.GTK else client.title


def _printing_dialog(guest, client, deadline):
    from .printing_fixtures import PrintDialog
    inventory = semantic_ui_inventory(guest, within_seconds=deadline.remaining)
    if inventory.get("session_id") != client.terminal.instance.session:
        raise StaleObservation("the Print dialog belongs to another desktop session")
    document_label = "Document: " + _dialog_title(client)
    candidates = []
    for source in inventory.get("sources", []):
        if source.get("application_id") != "seeddesk-desktop" or source.get("status") == "unavailable":
            continue
        nodes = source.get("nodes", [])
        for node in nodes:
            if node.get("role") != "text" or node.get("label") != document_label:
                continue
            parent = node.get("parent")
            if type(parent) is not int or not 0 <= parent < len(nodes):
                raise ValueError("the printed document has no actual dialog parent")
            dialog = nodes[parent]
            identity = dialog.get("control_id")
            if dialog.get("role") != "dialog" or dialog.get("label") != "Print document" or not identity:
                raise ValueError("the printed document has no actual dialog creation identity")
            output_index = dialog.get("parent")
            if type(output_index) is not int or not 0 <= output_index < len(nodes):
                raise ValueError("the Print dialog has no output owner")
            output = nodes[output_index]
            scope = output.get("value")
            if output.get("role") != "output" or output.get("parent") is not None or not output.get("control_id"):
                raise ValueError("the Print dialog has no stable output owner")
            if not isinstance(scope, dict) or scope.get("kind") != "scope" or scope.get("complete") is not True:
                continue
            if scope.get("modal") != {"identity": identity, "title": "Print document"}:
                continue
            def reference(raw):
                intent = Selector("seeddesk-desktop", raw["role"], raw["label"],
                    build=source.get("build_id"), control_id=raw["control_id"],
                    observation=client.receiver.token, session=inventory["session_id"])
                matches = intent.matching(inventory)
                if len(matches) != 1:
                    raise RuntimeError("the Print control did not resolve in its observed scope")
                return ControlRef.from_node("seeddesk-desktop", matches[0])
            buttons = {}
            for raw in nodes:
                if raw.get("parent") == parent and raw.get("role") == "button":
                    if raw.get("control_id") in {f"print:{identity}:control:5", f"print:{identity}:control:6"}:
                        buttons[raw["control_id"]] = raw
            if len(buttons) != 2:
                continue
            candidates.append(PrintDialog(client, reference(output), reference(dialog),
                reference(buttons[f"print:{identity}:control:6"]),
                reference(buttons[f"print:{identity}:control:5"]), identity, document_label))
    if len(candidates) > 1:
        raise RuntimeError("multiple Print dialogs claim the allocated document title")
    return candidates[0] if candidates else None


def _exact_print_job(jobs, number, uri):
    """One server's identity; CUPS and the receiver allocate unrelated IDs."""
    from urllib.parse import urlsplit

    def destination(value):
        if type(value) is not str:
            raise ValueError("the real print job omitted its destination URI")
        parsed = urlsplit(value)
        if (parsed.scheme != "ipp" or not parsed.hostname or parsed.username is not None
                or parsed.query or parsed.fragment):
            raise ValueError("the real print job has an invalid destination URI")
        return parsed.hostname.lower().rstrip("."), parsed.port or 631, parsed.path

    if type(jobs) is not list or len(jobs) != 1 or type(jobs[0]) is not dict:
        raise RuntimeError("printing did not retain exactly one job in this server")
    job = jobs[0]
    if (type(number) is not int or number <= 0 or type(job.get("job-id")) is not int
            or job["job-id"] != number or destination(job.get("job-printer-uri")) != destination(uri)
            or type(job.get("job-uri")) is not str
            or type(job.get("job-uuid")) is not str or not job["job-uuid"].startswith("urn:uuid:")
            or type(job.get("job-state")) is not int or job["job-state"] not in range(3, 10)):
        raise RuntimeError("the print job does not match its exact server, number and destination")
    endpoint, object_uri = destination(uri), destination(job["job-uri"])
    path = f"/jobs/{number}" if endpoint[2].startswith("/printers/") else endpoint[2].rstrip("/") + f"/{number}"
    if object_uri[:2] != endpoint[:2] or object_uri[2] != path:
        raise RuntimeError("the print job URI names another server or job object")
    return job


def _approved_print_options(job):
    """The receiver may encode A4 as the equivalent standard media collection."""
    from .printing_probe import same_json

    media = job.get("media-col", {})
    size = media.get("media-size", {}) if type(media) is dict else {}
    a4 = job.get("media") == "iso_a4_210x297mm" or same_json(size, {"x-dimension": 21000, "y-dimension": 29700})
    if (type(job.get("copies")) is not int or job["copies"] != 2
            or job.get("sides") != "two-sided-long-edge" or not a4):
        raise RuntimeError("the real print job lost the approved copies, sides or A4 media")


def _exact_user_default(text, queue):
    import shlex

    if len(text.encode()) > 65536:
        raise ValueError("the per-user printer preferences exceeded their observation bound")
    defaults = []
    for line in text.splitlines():
        fields = shlex.split(line, comments=True)
        if fields and fields[0] == "Default":
            if len(fields) < 2:
                raise ValueError("the per-user default printer record has no queue")
            defaults.append(fields[1])
    if defaults != [queue]:
        raise RuntimeError("the exact default printer was not saved once for this user")

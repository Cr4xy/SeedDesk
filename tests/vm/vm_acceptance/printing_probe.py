#!/usr/bin/python3
"""
Guest-side observations of installed CUPS and the allocated real IPP sink; only ``release`` controls
a fixture callback.
No command may submit a document, add a queue, invent job attributes, or retry a mutating operation.
"""
from __future__ import annotations

import errno
import hashlib
import json
import ipaddress
import os
from pathlib import Path
import plistlib
import re
import socket
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlsplit, urlunsplit


MAX_DOCUMENT = 2 * 1024 * 1024
MAX_PIPELINE_RESULT = 16 * 1024


def pipeline_result(lines, packages):
    """GuestProbeProcess admits 32 KiB including framing, so bound serialized JSON (including
    escaping) to prevent a 64 KiB log from erasing the diagnosed refusal.
    """
    selected = [line for line in lines
                if re.search(r"filter|backend|argv\[|copies|PDFTOPDF|hardware", line, re.IGNORECASE)]
    result = dict(scheduler="\n".join(selected), scheduler_job_lines=len(lines),
                  scheduler_selected_lines=len(selected), scheduler_truncated=False,
                  packages=dict(packages, truncated=False))
    texts = ((result, "scheduler"), (result["packages"], "stdout"), (result["packages"], "stderr"))
    while len(json.dumps(result).encode()) > MAX_PIPELINE_RESULT:
        owner, key = max(texts, key=lambda item: len(json.dumps(item[0].get(item[1], ""))))
        text = owner[key]
        owner[key] = text[:len(text) // 2]
        if owner is result:
            result["scheduler_truncated"] = True
        else:
            owner["truncated"] = True
    return result


def same_json(value, expected):
    """Identity equality never coerces bools, integers or nested primitives."""
    if type(value) is not type(expected):
        return False
    if type(expected) is dict:
        return (all(type(key) is str for key in value) and value.keys() == expected.keys()
                and all(same_json(value[key], wanted) for key, wanted in expected.items()))
    if type(expected) is list:
        return len(value) == len(expected) and all(same_json(a, b) for a, b in zip(value, expected))
    return type(expected) in (str, int, bool, type(None)) and value == expected


def valid_birth(value):
    return (type(value) is dict and set(value) == {"pid", "start_ticks"}
            and all(type(item) is int and item > 0 for item in value.values()))


def valid_document(value):
    return (type(value) is dict and set(value) == {"bytes", "sha256", "pages"}
            and type(value["bytes"]) is int and 0 < value["bytes"] <= MAX_DOCUMENT
            and type(value["pages"]) is int and value["pages"] > 0
            and type(value["sha256"]) is str and len(value["sha256"]) == 64
            and all(character in "0123456789abcdef" for character in value["sha256"]))


def valid_callback(value, allocation, *, reaped=False):
    fields = {"allocation", "job", "birth", "parent", "path", "document", "options"}
    if reaped:
        fields.add("reaped")
    return (type(value) is dict and set(value) == fields and value["allocation"] == allocation
            and type(value["job"]) is int and value["job"] > 0
            and valid_birth(value["birth"]) and valid_birth(value["parent"])
            and type(value["path"]) is str and value["path"].startswith("/")
            and len(value["path"].encode()) <= 4096 and "\0" not in value["path"]
            and valid_document(value["document"])
            and type(value["options"]) is dict and len(value["options"]) <= 128
            and all(type(key) is str and type(item) is str and len(item.encode()) <= 4096
                    for key, item in value["options"].items())
            and (not reaped or type(value["reaped"]) is bool))


def remaining(end):
    result = end - time.monotonic()
    if result <= 0:
        raise TimeoutError("the original printing observation deadline expired")
    return result


def birth(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    return dict(pid=pid, start_ticks=int(fields[19]))


def gone(identity):
    if not valid_birth(identity):
        raise ValueError("the process observation has no exact integer birth")
    try:
        return not same_json(birth(identity["pid"]), identity)
    except OSError as error:
        if error.errno in (errno.ENOENT, errno.ESRCH):
            return True
        raise


def publish(path, value):
    temporary = path.with_suffix(".new")
    with temporary.open("x") as stream:
        json.dump(value, stream, sort_keys=True)
    if path.exists():
        raise RuntimeError("the allocated printing receipt was already published")
    temporary.replace(path)


def pdf(path, end):
    with path.open("rb") as stream:
        before = os.fstat(stream.fileno())
        if not stat.S_ISREG(before.st_mode) or not 0 < before.st_size <= MAX_DOCUMENT:
            raise RuntimeError("the printer document is not a bounded regular file")
        data = stream.read(MAX_DOCUMENT + 1)
        after = os.fstat(stream.fileno())
    if (len(data) != before.st_size or not data.startswith(b"%PDF-")
            or not data.rstrip().endswith(b"%%EOF")
            or (before.st_size, before.st_mtime_ns) != (after.st_size, after.st_mtime_ns)):
        raise RuntimeError("the printer has no complete unchanged PDF document")
    info = subprocess.run(["/usr/bin/pdfinfo", str(path)], check=True, capture_output=True,
                          stdin=subprocess.DEVNULL, text=True, env={"LC_ALL": "C", "PATH": "/usr/bin:/bin"},
                          timeout=remaining(end)).stdout
    pages = next((int(line.split(":", 1)[1]) for line in info.splitlines() if line.startswith("Pages:")), None)
    if pages is None or pages <= 0:
        raise RuntimeError("the complete receiver PDF has no parsed pages")
    return dict(bytes=len(data), sha256=hashlib.sha256(data).hexdigest(), pages=pages)


def valid_fixture_rasters(value, expected, *, source):
    if (not valid_document(expected) or type(source) is not bool
            or type(value) is not dict or set(value) != {"document", "page_kinds"}
            or not same_json(value["document"], expected)
            or type(value["page_kinds"]) is not list
            or len(value["page_kinds"]) != expected["pages"]):
        return False
    kinds = value["page_kinds"]
    return (kinds == ["content"] if source else
            0 < len(kinds) <= 4 and "content" in kinds
            and all(type(kind) is str and kind in {"content", "blank"} for kind in kinds))


def valid_fixture_proof(value, expected, *, source):
    if not valid_fixture_rasters(value, expected, source=source):
        return False
    kinds = value["page_kinds"]
    return source or (kinds.count("content") == 1 and kinds.count("blank") <= 1)


def require_receiver_page_sequence(value, expected):
    if not valid_fixture_proof(value, expected, source=False):
        raise RuntimeError("the printing fixture lost its single content page or blank duplex side")


def valid_receiver_rasters(value, expected):
    """Keep colour selection separate from every fixed-shape assertion."""
    if type(value) is not dict or set(value) != {"document", "page_kinds", "page_rasters"}:
        return False
    content = {key: value[key] for key in ("document", "page_kinds")}
    if (not valid_fixture_rasters(content, expected, source=False)
            or type(value["page_rasters"]) is not list
            or len(value["page_rasters"]) != expected["pages"]):
        return False
    copies = []
    for kind, raster in zip(value["page_kinds"], value["page_rasters"]):
        if (type(raster) is not dict or set(raster) != {"sha256", "colour"}
                or type(raster["sha256"]) is not str or len(raster["sha256"]) != 64
                or any(character not in "0123456789abcdef" for character in raster["sha256"])):
            return False
        colour = raster["colour"]
        if kind == "blank":
            if colour is not None:
                return False
        else:
            if (type(colour) is not list or len(colour) != 3
                    or any(type(channel) is not int or not 0 <= channel <= 255 for channel in colour)
                    or colour == [255, 255, 255]):
                return False
            copies.append(raster)
    return all(same_json(copy, copies[0]) for copy in copies)


def require_receiver_exact_colour(value, expected):
    if not valid_receiver_rasters(value, expected):
        raise RuntimeError("the receiver has no uniform fixed-shape raster proof")
    if any(raster["colour"] != [51, 102, 153]
           for kind, raster in zip(value["page_kinds"], value["page_rasters"]) if kind == "content"):
        raise RuntimeError("the printing fixture has foreign, misplaced or extra page marks")


def fixture_pdf(path, expected, end, *, source):
    value = _fixture_pdf_rasters(path, expected, end, source=source)
    if any(raster["colour"] != [51, 102, 153]
           for kind, raster in zip(value["page_kinds"], value["page_rasters"]) if kind == "content"):
        raise RuntimeError("the printing fixture has foreign, misplaced or extra page marks")
    return {key: value[key] for key in ("document", "page_kinds")}


def receiver_rasters(path, expected, end):
    value = _fixture_pdf_rasters(path, expected, end, source=False)
    if not valid_receiver_rasters(value, expected):
        raise RuntimeError("the receiver content copies have different complete rasters")
    return value


def _fixture_pdf_rasters(path, expected, end, *, source):
    """
    Whole-raster oracle for this synthetic GTK fixture (not general PDF equivalence): 1 logical
    source page, up to 4 upright A4 receiver pages with exact bounds and uniform fill.
    Separate checks enforce exact colour and 1 content page with at most 1 blank duplex reverse
    side.
    """
    if (not valid_document(expected) or type(source) is not bool
            or expected["pages"] > (1 if source else 4)):
        raise ValueError("the printing fixture has an invalid document bound")
    with path.open("rb") as stream:
        before = os.fstat(stream.fileno())
        if not stat.S_ISREG(before.st_mode) or before.st_size != expected["bytes"]:
            raise RuntimeError("the printing fixture document changed")
        data = stream.read(MAX_DOCUMENT + 1)
    if len(data) != expected["bytes"] or hashlib.sha256(data).hexdigest() != expected["sha256"]:
        raise RuntimeError("the printing fixture document changed")
    environment = {"LC_ALL": "C", "PATH": "/usr/bin:/bin"}
    with tempfile.TemporaryDirectory(prefix="seeddesk-print-content-") as directory:
        # All parsing and rasterization use this exact digest-admitted copy.
        document = Path(directory) / "document.pdf"
        document.write_bytes(data)  # atomic-write: exempt read only by this process, after the write returns
        actual = pdf(document, end)
        if not same_json(actual, expected):
            raise RuntimeError("the printing fixture page count or bytes changed")
        info = subprocess.run(["/usr/bin/pdfinfo", "-f", "1", "-l", str(actual["pages"]), str(document)],
            check=True, capture_output=True, stdin=subprocess.DEVNULL, text=True,
            env=environment, timeout=remaining(end)).stdout
        sizes = re.findall(r"(?m)^Page\s+(\d+) size:\s+(\S+) x (\S+) pts(?: .*)?$", info)
        rotations = re.findall(r"(?m)^Page\s+(\d+) rot:\s+(\S+)$", info)
        if (sizes != [(str(page), "595.276", "841.89") for page in range(1, actual["pages"] + 1)]
                or rotations != [(str(page), "0") for page in range(1, actual["pages"] + 1)]):
            raise RuntimeError("the fixed printing fixture lost its upright A4 page geometry")
        white = b"\xff\xff\xff"
        width, height = 596, 842
        blank = white * (width * height)

        def rectangle(x, y, w, h, colour):
            row = white * x + colour * w + white * (width - x - w)
            return white * (width * y) + row * h + white * (width * (height - y - h))

        # The actual GTK default 18pt margins place its (20,20,100,60)
        # drawing at (38,38). The fixture's driverless printable-area fit is
        # the second exact footprint, observed in the held receiver PDF.
        patterns = [(38, 38, 100, 60)]
        if not source:
            patterns.append((49, 39, 96, 58))
        kinds, rasters = [], []
        for page in range(1, actual["pages"] + 1):
            rendered = subprocess.run(["/usr/bin/pdftoppm", "-r", "72", "-scale-to", "842",
                "-aa", "no", "-aaVector", "no", "-f", str(page), "-l", str(page), "-singlefile",
                str(document)], check=True, capture_output=True, stdin=subprocess.DEVNULL,
                env=environment, timeout=remaining(end)).stdout
            header = b"P6\n596 842\n255\n"
            if not rendered.startswith(header) or len(rendered) != len(header) + len(blank):
                raise RuntimeError("the fixed printing fixture raster has unexpected geometry")
            pixels = rendered[len(header):]
            colour = None
            if pixels == blank:
                kinds.append("blank")
            else:
                for x, y, w, h in patterns:
                    offset = (width * y + x) * 3
                    fill = pixels[offset:offset + 3]
                    if fill != white and pixels == rectangle(x, y, w, h, fill):
                        colour = list(fill)
                        kinds.append("content")
                        break
                else:
                    raise RuntimeError("the printing fixture has foreign, misplaced or extra page marks")
            rasters.append(dict(sha256=hashlib.sha256(pixels).hexdigest(), colour=colour))
        result = dict(document=actual, page_kinds=kinds)
        if not valid_fixture_rasters(result, expected, source=source):
            raise RuntimeError("the printing fixture has no bounded exact content page proof")
        return dict(result, page_rasters=rasters)


def response_attributes(raw):
    """ipptool also verifies the actual response's IPP request ID and syntax."""
    if len(raw) > 4 * 1024 * 1024:
        raise ValueError("the IPP observation exceeded its bounded document")
    value = plistlib.loads(raw)
    tests = value.get("Tests")
    if (value.get("Successful") is not True or type(tests) is not list or len(tests) != 1
            or tests[0].get("Successful") is not True or tests[0].get("Skipped") is True
            or tests[0].get("StatusCode") != "successful-ok"):
        raise RuntimeError("the real IPP observation did not complete successfully")
    groups = tests[0].get("ResponseAttributes")
    if type(groups) is not list or any(type(group) is not dict for group in groups):
        raise ValueError("the IPP response omitted its attribute groups")
    return groups


def ipp(root, uri, operation, end):
    if operation not in {"Get-Printer-Attributes", "Get-Jobs"}:
        raise ValueError("only declared read-only IPP observations are allowed")
    extra = ("ATTR keyword which-jobs all\nATTR boolean my-jobs false\n"
             if operation == "Get-Jobs" else "")
    attributes = ("job-id,job-uri,job-uuid,job-printer-uri,job-state,copies,media,media-col,sides"
                  if operation == "Get-Jobs" else
                  "printer-uuid,printer-is-accepting-jobs,document-format-supported,device-uri")
    source = ("{\nOPERATION " + operation + "\nGROUP operation-attributes-tag\n"
              "ATTR charset attributes-charset utf-8\n"
              "ATTR language attributes-natural-language en\nATTR uri printer-uri $uri\n"
              "ATTR name requesting-user-name seedtest\nATTR keyword requested-attributes " + attributes + "\n"
              + extra + "STATUS successful-ok\n}\n")
    with tempfile.NamedTemporaryFile(mode="w", suffix=".test", dir=root) as test:
        test.write(source)
        test.flush()
        result = subprocess.run(["/usr/bin/ipptool", "-X", "-T", str(remaining(end)), uri, test.name],
                                stdin=subprocess.DEVNULL, check=False, capture_output=True, timeout=remaining(end))
    if result.returncode:
        raise RuntimeError("the read-only IPP query failed: " + result.stderr.decode(errors="replace")[-2048:])
    groups = response_attributes(result.stdout)
    if operation == "Get-Jobs":
        return [group for group in groups if "job-id" in group]
    printers = [group for group in groups if "printer-uuid" in group]
    if len(printers) != 1:
        raise RuntimeError("the IPP response did not name exactly one printer UUID")
    return printers[0]


def callback(root, config, document):
    number = int(os.environ["IPP_JOB_ID"])
    if number <= 0:
        raise ValueError("the real IPP callback has no positive job identity")
    if document.resolve().parent != (root / "sink").resolve() or document.suffix != ".pdf":
        raise ValueError("the callback document is outside its private receiver spool")
    path = root / "receipts" / f"{number}.json"
    if path.exists():
        raise RuntimeError("the receiver delivered a document more than once")
    # The service unit owns this callback and its descendants on every exit.
    # There is no timed callback lifetime: success requires an explicit release.
    receipt = dict(allocation=config["allocation"], job=number, birth=birth(os.getpid()),
                   parent=birth(os.getppid()), path=str(document),
                   document=pdf(document, time.monotonic() + config["guard_seconds"]),
                   options={key: value for key, value in os.environ.items()
                            if key.startswith("IPP_") or key == "CONTENT_TYPE"})
    with socket.socket(socket.AF_UNIX) as listener:
        listener.bind(str(root / "receipts" / f"{number}.sock"))
        listener.listen(1)
        publish(path, receipt)
        peer, _ = listener.accept()
        with peer, peer.makefile("rb") as stream:
            raw = stream.readline(4097)
            if len(raw) > 4096 or not raw.endswith(b"\n"):
                raise ValueError("the receiver completion decision was incomplete")
            decision = json.loads(raw)
            if not any(same_json(decision, dict(allocation=config["allocation"], job=number, finish=outcome))
                       for outcome in ("success", "failure")):
                raise ValueError("the receiver completion decision names another allocation")
    if decision["finish"] == "failure":
        print("ERROR: Explicit fixture document failure.", file=sys.stderr)
        return 1
    print("ATTR: job-impressions=1 job-impressions-completed=1", file=sys.stderr)
    return 0


def scheduler_log(config, end):
    """The last 4 MiB of the scheduler's log, line by line: its own file, or,
    where the distribution logs it to the journal, the unit's messages."""
    source = config.get("scheduler_log", "/var/log/cups/error_log")
    if source.startswith("journal:"):
        result = subprocess.run(["/usr/bin/journalctl", "--no-pager", "--output=cat", "--lines=60000",
                                 "--unit", source.removeprefix("journal:")],
                                stdin=subprocess.DEVNULL, capture_output=True, check=True, timeout=remaining(end))
        return result.stdout[-4 * 1024 * 1024:].decode(errors="replace").splitlines()
    with Path(source).open("rb") as stream:
        stream.seek(0, 2)
        stream.seek(max(0, stream.tell() - 4 * 1024 * 1024))
        return stream.read().decode(errors="replace").splitlines()


def observe(root, config, request, end):
    command = request["command"]
    if command == "diagnostic":
        if request["kind"] == "pipeline":
            number = request["job"]
            if type(number) is not int or not 0 < number <= 0x7fffffff:
                raise ValueError("the printing diagnostic has no exact job number")
            lines = scheduler_log(config, end)
            marker = f"[Job {number}] "
            scheduler = [line for line in lines if marker in line]
            argv = (["pacman", "-Q"] if shutil.which("pacman") else
                    ["rpm", "-qa", "--queryformat=%{NAME} %|EPOCH?{%{EPOCH}:}:{}|%{VERSION}-%{RELEASE}\n"] if shutil.which("rpm") else
                    ["dpkg-query", "-W", "-f=${Package} ${Version}\n"] if shutil.which("dpkg-query") else None)
            packages = dict(available=False)
            if argv is not None:
                result = subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True,
                                        text=True, timeout=remaining(end))
                selected = [line for line in result.stdout.splitlines()
                            if re.match(r"^(cups|libcups|libppd|pdfio)(?:\S*)\s", line)]
                packages = dict(available=True, returncode=result.returncode,
                                stdout="\n".join(selected)[-8192:], stderr=result.stderr[-2048:])
            return pipeline_result(scheduler, packages)
        commands = {
            "services": ["/usr/bin/journalctl", *[arg for service in config["services"] for arg in ("-u", service)], "-u", config["unit"],
                         "--no-pager", "-n", "150"],
            "queues": ["/usr/bin/lpstat", "-t"],
            "devices": [config["lpinfo"], "-v"],
            "sink-log": ["/usr/bin/tail", "-c", "8192", "--", str(root / "sink.log")],
            "sink": ["/usr/bin/ipptool", "-tv", "ipp://localhost:8631/ipp/print",
                     "/usr/share/cups/ipptool/get-printer-attributes.test"],
            "discovery": ["/usr/bin/ippfind", "-T", "1", "_ipp._tcp", "--literal-name", config["name"], "--print"],
        }
        if request["kind"] == "client":
            path = Path(request["path"])
            if (not path.is_absolute() or path.parent.parent != Path("/run/user")
                    or not path.name.startswith("seeddesk-portal-vm-")
                    or not (path.name.endswith(".json") or path.name.endswith(".json.log"))):
                raise ValueError("the Printing diagnostic names an undeclared client file")
            argv = ["/usr/bin/tail", "-c", "8192", "--", str(path)]
        else:
            argv = commands[request["kind"]]
        result = subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True, timeout=remaining(end))
        return dict(returncode=result.returncode, stdout=result.stdout[-8192:].decode(errors="replace"),
                    stderr=result.stderr[-2048:].decode(errors="replace"))
    if command == "advertisements":
        # This is a bounded read-only browse, not the listener's lifetime.
        # The host repeats observations under its original prepare deadline.
        reply = subprocess.run(["/usr/bin/ippfind", "-T", "1", "_ipp._tcp", "--literal-name",
            config["name"], "--port", "8631", "--print"], capture_output=True,
            stdin=subprocess.DEVNULL, text=True, timeout=remaining(end))
        if reply.returncode not in {0, 1}:
            raise RuntimeError("Avahi's advertised printer could not be observed: " + reply.stderr[-2048:])
        addresses = []
        for uri in sorted(set(reply.stdout.splitlines())):
            parsed = urlsplit(uri)
            if (parsed.scheme != "ipp" or not parsed.hostname or parsed.port != 8631
                    or parsed.path != "/ipp/print" or parsed.query or parsed.fragment or parsed.username):
                raise ValueError("Avahi returned another printer's endpoint")
            resolved = subprocess.run(["/usr/bin/busctl", "--system", "--", "call", "org.freedesktop.Avahi", "/",
                "org.freedesktop.Avahi.Server", "ResolveHostName", "iisiu", "-1", "-1",
                parsed.hostname, "0", "0"], check=True, capture_output=True,
                stdin=subprocess.DEVNULL, text=True, timeout=remaining(end)).stdout
            fields = shlex.split(resolved)
            if (len(fields) != 7 or fields[0] != "iisisu" or fields[4] != "0"
                    or fields[3].lower().rstrip(".") != parsed.hostname.lower().rstrip(".")):
                raise ValueError("Avahi did not resolve its exact advertised IPv4 endpoint")
            address = ipaddress.ip_address(fields[5])
            if address.version != 4 or address.is_loopback or address.is_unspecified or address.is_multicast:
                raise ValueError("Avahi's printer did not resolve on an advertised guest interface")
            addresses.append(dict(uri=uri, address=urlunsplit(
                ("ipp", f"{address}:{parsed.port}", parsed.path, "", ""))))
        return addresses
    if command == "trace":
        number = request["job"]
        lines = scheduler_log(config, end)
        prefix = f"[Job {number}] "
        scheduler = [line.split(prefix, 1)[1] for line in lines if prefix in line]
        scheduler = [line for line in scheduler if line.startswith("job-uri uri ") or line == "Job completed."]
        with (root / "sink.log").open("rb") as stream:
            stream.seek(0, 2)
            stream.seek(max(0, stream.tell() - 4 * 1024 * 1024))
            receiver_lines = stream.read().decode(errors="replace").splitlines()
        marker = f"[Job {request['sink_job']}] "
        receiver = [line for line in receiver_lines if marker + "Processing time was " in line]
        return dict(scheduler=scheduler, receiver=receiver)
    if command == "printer":
        return ipp(root, request["uri"], "Get-Printer-Attributes", end)
    if command == "jobs":
        return ipp(root, request["uri"], "Get-Jobs", end)
    if command == "documents":
        result = []
        for path in sorted((root / "receipts").glob("*.json")):
            value = json.loads(path.read_text())
            if not valid_callback(value, config["allocation"]):
                raise RuntimeError("a receiver document has malformed or foreign evidence")
            result.append(dict(value, reaped=gone(value["birth"])))
        return result
    if command == "release":
        number, outcome = request["job"], request["outcome"]
        receipt = json.loads((root / "receipts" / f"{number}.json").read_text())
        if (type(number) is not int or number <= 0 or not valid_callback(receipt, config["allocation"])
                or not same_json(receipt["job"], number)
                or outcome not in {"success", "failure"} or gone(receipt["birth"])):
            raise ValueError("the held receiver has no matching completion decision")
        # Latch before delivery. A lost reply cannot authorize a second send.
        decision = dict(allocation=config["allocation"], job=number, finish=outcome)
        publish(root / "receipts" / f"{number}.decision", decision)
        with socket.socket(socket.AF_UNIX) as peer:
            peer.settimeout(remaining(end))
            peer.connect(str(root / "receipts" / f"{number}.sock"))
            peer.sendall(json.dumps(decision).encode() + b"\n")
        return decision
    if command == "pdf":
        return pdf(Path(request["path"]), end)
    if command == "fixture_pdf":
        return fixture_pdf(Path(request["path"]), request["expected"], end, source=request["source"])
    if command == "receiver_rasters":
        return receiver_rasters(Path(request["path"]), request["expected"], end)
    raise ValueError("printing has no such observation")


SINK_SERVICE = r'''import json, os, pwd, subprocess, sys
from pathlib import Path
root = Path(sys.argv[1])
config = json.loads((root / 'printing.json').read_text())
def birth(pid):
    return dict(pid=pid, start_ticks=int(Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()[19]))
user = pwd.getpwnam(config['user'])
# The shared root custodian is already admitted and retains signal authority;
# only this real printer child drops to the ordinary desktop user's identity.
with (root / 'sink.log').open('xb') as log:
    server = subprocess.Popen([config['ippeveprinter'], '-vv', '-p', '8631', '-2', '-s', '20,10',
        '-f', 'application/pdf', '-k', '-d', str(root / 'sink'), '-c', str(root / 'consume'), config['name']],
        stdin=subprocess.DEVNULL, stdout=log, stderr=log,
        user=user.pw_uid, group=user.pw_gid, extra_groups=os.getgrouplist(user.pw_name, user.pw_gid),
        env={'HOME': user.pw_dir, 'USER': user.pw_name, 'PATH': '/usr/sbin:/usr/bin:/sbin:/bin', 'LC_ALL': 'C'})
    try:
        publish(dict(kind='printer-started', allocation=config['allocation'], server=birth(server.pid)))
        status = server.wait()
        if status:
            raise RuntimeError('the actual IPP printer exited unsuccessfully: ' + str(status))
    finally:
        if server.poll() is None:
            server.terminate()
            server.wait()
'''


OBSERVATION_SERVICE = r'''import json, os, pwd, runpy, sys, time
from pathlib import Path
root, request = Path(sys.argv[1]), json.loads(sys.argv[2])
config = json.loads((root / 'printing.json').read_text())
user = pwd.getpwnam('root' if request.pop('privileged') else config['user'])
os.environ.clear()
os.environ.update(HOME=user.pw_dir, USER=user.pw_name, LC_ALL='C', PATH='/usr/sbin:/usr/bin:/sbin:/bin')
os.setgroups(os.getgrouplist(user.pw_name, user.pw_gid))
os.setgid(user.pw_gid)
os.setuid(user.pw_uid)
probe = runpy.run_path(str(root / 'probe.py'))
if request['allocation'] != config['allocation']:
    raise ValueError('the printing observation names another allocation')
try:
    result = probe['observe'](root, config, request, time.monotonic() + request['seconds'])
    outcome = dict(success=True, result=result, failure=None)
except Exception as error:
    outcome = dict(success=False, result=None,
                   failure=dict(kind=type(error).__name__, detail=str(error)[-2048:]))
publish(dict(allocation=config['allocation'], sequence=request['sequence'], **outcome))
'''


def main():
    root = Path(__file__).resolve().parent
    config = json.loads((root / "printing.json").read_text())
    if sys.argv[1] == "callback":
        return callback(root, config, Path(sys.argv[-1]))
    request = json.loads(sys.argv[1])
    if request["allocation"] != config["allocation"]:
        raise ValueError("the printing observation names another allocation")
    result = observe(root, config, request, time.monotonic() + request["seconds"])
    print(json.dumps(dict(allocation=config["allocation"], sequence=request["sequence"], result=result)))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

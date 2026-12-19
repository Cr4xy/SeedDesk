#!/usr/bin/env python3
"""Disposable IPP scheduler for wire/lifecycle tests; never contacts a printer. Keeps exact
Print-Job bytes and exposes refusal/lost-reply states via its private dir (the VM case checks real
CUPS and ippeveprinter).
"""
import json
import os
from pathlib import Path
import socket
import struct
import sys

root = Path(sys.argv[1])
socket_path = root / "cups.sock"
jobs = []


def _publish_whole(path, data, encoding="utf-8"):
    """Atomically replace path so polling readers see old or complete new data; duplicates
    scripts/atomic_file.py because this fixture runs standalone beside Rust tests.
    """
    path = Path(path)
    staged = path.with_name(f".{path.name}.{os.urandom(6).hex()}.partial")
    with open(staged, "xb") as stream:
        stream.write(data.encode(encoding) if isinstance(data, str) else data)
    os.replace(staged, path)


def attribute(tag, name, value):
    if isinstance(value, str):
        value = value.encode()
    elif isinstance(value, int):
        value = struct.pack(">I", value)
    name = name.encode()
    return bytes([tag]) + struct.pack(">H", len(name)) + name + struct.pack(">H", len(value)) + value


def parse(body):
    at = 8
    result = {}
    name = ""
    while at < len(body):
        tag = body[at]
        at += 1
        if tag == 3:
            return result, body[at:]
        if tag < 16:
            continue
        length = int.from_bytes(body[at:at+2], "big")
        at += 2
        if length:
            name = body[at:at+length].decode()
        at += length
        length = int.from_bytes(body[at:at+2], "big")
        at += 2
        value = body[at:at+length]
        at += length
        result[name] = int.from_bytes(value, "big") if tag in (0x21, 0x23) else value.decode(errors="replace")
    raise ValueError("missing end of attributes")


def devices():
    """CUPS-Get-Devices response groups matching real scheduler backend classes and schemes,
    intentionally including ones no driverless queue can be added for.
    """
    found = [
        ("network", "socket://192.0.2.42:9100", "Example Laser 100", "Example Laser 100"),
        ("network", "ipps://printer.local:631/ipp/print", "Office printer", "Unknown"),
        ("network", "dnssd://Office%20printer._ipp._tcp.local/cups", "Office printer", "Unknown"),
        ("direct", "usb://Example/Laser-100?serial=A1", "Example Laser 100", "Example Laser 100"),
        ("file", "file:///dev/null", "Local file", "Unknown"),
    ]
    payload = b""
    for device_class, uri, info, model in found:
        payload += b"\x04"
        payload += attribute(0x44, "device-class", device_class)
        payload += attribute(0x45, "device-uri", uri)
        payload += attribute(0x41, "device-info", info)
        payload += attribute(0x41, "device-make-and-model", model)
    return payload


def printer():
    value = b"\x04"
    for name, text in [("printer-name", "Fixture"), ("printer-state-reasons", "offline" if (root / "offline").exists() else "none"), ("media-supported", "iso_a4_210x297mm"), ("media-default", "iso_a4_210x297mm"), ("sides-default", "one-sided"), ("print-color-mode-default", "monochrome"), ("document-format-supported", "application/pdf")]:
        value += attribute(0x42 if name == "printer-name" else 0x44, name, text)
    for name, choices in [("sides-supported", ["one-sided", "two-sided-long-edge", "two-sided-short-edge"]), ("print-color-mode-supported", ["monochrome", "color"])]:
        for index, choice in enumerate(choices):
            value += attribute(0x44, name if index == 0 else "", choice)
    value += attribute(0x23, "printer-state", 5 if (root / "offline").exists() else 3)
    value += attribute(0x22, "printer-is-accepting-jobs", b"\0" if (root / "refuse").exists() else b"\1")
    value += attribute(0x33, "copies-supported", struct.pack(">II", 1, 9))
    value += attribute(0x21, "copies-default", 1)
    return value


with socket.socket(socket.AF_UNIX) as listener:
    listener.bind(str(socket_path))
    listener.listen(16)
    os.chmod(socket_path, 0o600)
    (root / "ready").touch()
    while True:
        connection, _ = listener.accept()
        with connection:
            connection.settimeout(5)
            try:
                stream = connection.makefile("rb")
                first = stream.readline(4096)
                if not first:
                    continue
                headers = {}
                while True:
                    line = stream.readline(4096)
                    if line == b"\r\n":
                        break
                    key, val = line.split(b":", 1)
                    headers[key.lower()] = val.strip()
                length = int(headers[b"content-length"])
                if length > 65 * 1024 * 1024:
                    continue
                body = stream.read(length)
                attrs, document = parse(body)
                operation = int.from_bytes(body[2:4], "big")
                # Require the same first-request local authentication scheme as
                # CUPS. Production verifies the username against SO_PEERCRED;
                # this independent fixture checks framing without host accounts.
                expected = ("PeerCred " + attrs.get("requesting-user-name", "")).encode()
                if headers.get(b"authorization") != expected:
                    connection.sendall(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    continue
                if operation == 2 and (root / "http-auth").exists():
                    connection.sendall(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    continue
                status = 0
                payload = b""
                if (root / "gone").exists():
                    status = 0x406
                elif operation == 0x4002 and (root / "hide-inventory").exists():
                    status = 0x406
                elif operation == 0x400b:
                    if (root / "devices-unauthorized").exists():
                        connection.sendall(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        continue
                    # A real scheduler reports each device as its backends find
                    # it, so the answer is streamed rather than measured first.
                    response = b"\x02\0\0\0" + body[4:8] + b"\x01" + attribute(0x47, "attributes-charset", "utf-8") + attribute(0x48, "attributes-natural-language", "en") + devices() + b"\x03"
                    connection.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: application/ipp\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
                    for at in range(0, len(response), 24):
                        piece = response[at:at+24]
                        connection.sendall(f"{len(piece):x}\r\n".encode() + piece + b"\r\n")
                    connection.sendall(b"0\r\n\r\n")
                    continue
                elif operation in (0x4002, 0x4001, 0xb):
                    payload = printer()
                elif operation in (0xa, 9):
                    seeded = root / "seed-jobs.json"
                    if seeded.exists():
                        jobs = json.loads(seeded.read_text())
                        seeded.unlink()
                    selected = jobs
                    if operation == 9:
                        selected = [j for j in jobs if j["id"] == attrs.get("job-id")]
                        if not selected:
                            status = 0x406
                    else:
                        selected = [j for j in jobs if j["id"] >= attrs.get("first-job-id", 1)]
                        which = attrs.get("which-jobs", "not-completed")
                        if which == "not-completed":
                            selected = [j for j in selected if j["state"] < 7]
                        elif which == "completed":
                            selected = [j for j in selected if j["state"] >= 7]
                        first_index = 0 if (root / "ignore-cursor").exists() else attrs.get("first-index", 1) - 1
                        selected = selected[first_index:]
                        if attrs.get("my-jobs") == "\x01":
                            selected = [j for j in selected if j.get("owner", "fixture-user") == attrs["requesting-user-name"]]
                        selected = selected[:attrs.get("limit", len(selected))]
                    for job in selected:
                        payload += b"\x02" + attribute(0x21, "job-id", job["id"])
                        payload += attribute(0x45, "job-printer-uri", "ipp://localhost/printers/" + job.get("destination", "Fixture"))
                        payload += attribute(0x42, "job-name", job.get("name", job.get("options", {}).get("job-name", "")))
                        payload += attribute(0x42, "job-originating-user-name", job.get("owner", "fixture-user"))
                        payload += attribute(0x23, "job-state", job["state"]) + attribute(0x44, "job-state-reasons", "none")
                        payload += attribute(0x21, "job-media-sheets-completed", 0) + attribute(0x21, "job-media-sheets", 1)
                elif operation == 2:
                    if (root / "unauthorized").exists():
                        status = 0x403
                    elif (root / "unsupported").exists():
                        status = 0x40b
                    elif (root / "refuse").exists():
                        status = 0x500
                    else:
                        job = {"id": len(jobs)+1, "state": 3, "options": attrs, "owner": attrs["requesting-user-name"]}
                        jobs.append(job)
                        _publish_whole(root / f"document-{job['id']}.pdf", document)
                        payload = b"\x02" + attribute(0x21, "job-id", job["id"])
                        _publish_whole(root / "jobs.json", json.dumps(jobs))
                        if (root / "lose-reply").exists():
                            continue
                elif operation in (8, 0xc, 0xd):
                    job = next((j for j in jobs if j["id"] == attrs.get("job-id")), None)
                    if job is None:
                        status = 0x406
                    elif job.get("owner", "fixture-user") != attrs["requesting-user-name"]:
                        status = 0x403
                    elif (root / "mutation-refused").exists():
                        status = 0x500
                    else:
                        job["state"] = {8: 7, 0xc: 4, 0xd: 3}[operation]
                        if (root / "finish-on-mutation").exists():
                            job["state"] = 9
                        _publish_whole(root / "jobs.json", json.dumps(jobs))
                        if (root / "lose-reply").exists():
                            continue
                else:
                    status = 0x501
                response = b"\x02\0" + struct.pack(">H", status) + body[4:8] + b"\x01" + attribute(0x47, "attributes-charset", "utf-8") + attribute(0x48, "attributes-natural-language", "en") + payload + b"\x03"
                connection.sendall(f"HTTP/1.1 200 OK\r\nContent-Type: application/ipp\r\nContent-Length: {len(response)}\r\nConnection: close\r\n\r\n".encode() + response)
            except (OSError, ValueError):
                continue

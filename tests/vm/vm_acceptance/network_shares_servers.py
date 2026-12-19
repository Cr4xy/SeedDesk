"""
Run-owned loopback Samba and stdlib HTTPS DAV fixtures copied into the guest without host config,
real trust anchors, or login passwords (Samba uses a private passdb for the guest account).
The DAV fixture implements only the tested writable-dataset browse/pull surface, with no upload or
real-server compatibility claim.
"""
from __future__ import annotations

import base64
import atomic_file
import hashlib
import hmac
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import pwd
import select
import shutil
import socket
import ssl
import stat
import subprocess
import time
from urllib.parse import quote, unquote_to_bytes, urlsplit
from xml.etree import ElementTree as ET


ACCOUNT = "seedtest"
DOMAIN = "WORKGROUP"
# Only runner/guest fixture code leases this value; no ordinary parameter or
# observation contains it. The user account's real password is never changed.
PASSWORD = "NetworkFixture-Read-Only-42"
SMB_PORT = 445
MAX_TREE_BYTES = 64 * 1024
MAX_TREE_NODES = 64
MAX_FILE_BYTES = 16 * 1024


def dataset(allocation, kind):
    if (type(allocation) is not str or len(allocation) != 32
            or any(c not in "0123456789abcdef" for c in allocation)
            or kind not in {"smb", "dav"}):
        raise ValueError("invalid network dataset allocation")
    return {
        "": None, "folder": None, "empty": None,
        "note.txt": ("Network fixture " + kind + " " + allocation + "\n").encode(),
        "folder/bytes.bin": bytes(range(256)) * 3 + b"\x00\xffend\n",
        "folder/space & name.txt": b"exact child bytes\n",
        "folder/caf\u00e9.txt": b"utf-8 filename, exact payload\n",
        "zero.bin": b"",
    }


def identity(path):
    info = os.lstat(path)
    if not stat.S_ISDIR(info.st_mode):
        raise RuntimeError("fixture root is not a real directory")
    return [info.st_dev, info.st_ino]


def require_root(root, expected):
    if identity(root) != expected:
        raise RuntimeError("refusing a replaced network fixture root")


def snapshot_tree(root):
    """
    Captures exact bounded file bytes and every directory without symlink traversal; mutations
    during read fail the sample.
    Empty directories are positive evidence, and the small owned dataset allows full bytes rather
    than digests.
    """
    nodes, used = {}, 0

    def signature(info):
        return (info.st_dev, info.st_ino, info.st_mode, info.st_size,
                info.st_mtime_ns, info.st_ctime_ns)

    def visit(parent, name, relative):
        nonlocal used
        before = os.stat(name, dir_fd=parent, follow_symlinks=False)
        flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
        if stat.S_ISDIR(before.st_mode):
            flags |= os.O_DIRECTORY
        elif not stat.S_ISREG(before.st_mode):
            raise RuntimeError("fixture tree contains a non-regular node")
        fd = os.open(name, flags, dir_fd=parent)
        try:
            opened = os.fstat(fd)
            if signature(before) != signature(opened):
                raise RuntimeError("fixture node changed before read")
            if len(nodes) >= MAX_TREE_NODES:
                raise RuntimeError("fixture tree exceeded its node bound")
            if stat.S_ISDIR(opened.st_mode):
                nodes[relative] = {"kind": "directory"}
                children = sorted(os.listdir(fd))
                for child in children:
                    visit(fd, child, child if not relative else relative + "/" + child)
                if sorted(os.listdir(fd)) != children:
                    raise RuntimeError("fixture directory changed during read")
            else:
                chunks, length = [], 0
                while True:
                    part = os.read(fd, MAX_FILE_BYTES + 1 - length)
                    if not part:
                        break
                    chunks.append(part)
                    length += len(part)
                    if length > MAX_FILE_BYTES:
                        raise RuntimeError("fixture file exceeded its byte bound")
                data = b"".join(chunks)
                used += len(data)
                if used > MAX_TREE_BYTES:
                    raise RuntimeError("fixture tree exceeded its byte bound")
                nodes[relative] = {"kind": "file", "hex": data.hex()}
            if (signature(opened) != signature(os.fstat(fd))
                    or signature(before) != signature(os.stat(name, dir_fd=parent, follow_symlinks=False))):
                raise RuntimeError("fixture node changed during read")
        finally:
            os.close(fd)

    visit(None, str(root), "")
    return nodes


def expected_tree(allocation, kind):
    return {path: {"kind": "directory"} if data is None else
            {"kind": "file", "hex": data.hex()} for path, data in dataset(allocation, kind).items()}


def samba_config(root):
    root = Path(root)
    # Every writable Samba state/config/lock/log path is below this allocation.
    return "\n".join((
        "[global]", "server role = standalone server", "workgroup = " + DOMAIN,
        "interfaces = 127.0.0.1", "bind interfaces only = yes", "smb ports = 445",
        "disable netbios = yes", "name resolve order = host", "server min protocol = SMB2",
        "load printers = no", "printing = bsd", "printcap name = /dev/null",
        "dns proxy = no", "map to guest = Never", "guest account = " + ACCOUNT,
        "unix password sync = no", "pam password change = no", "obey pam restrictions = no",
        "passdb backend = smbpasswd:" + str(root / "private/passdb"),
        *(key + " = " + str(root / directory) for key, directory in (
            ("private dir", "private"), ("lock directory", "lock"),
            ("state directory", "state"), ("cache directory", "cache"),
            ("pid directory", "pid"), ("ncalrpc dir", "rpc"))),
        "log file = " + str(root / "logs/smbd.log"), "log level = 0",
        "[protected]", "path = " + str(root / "smb"), "valid users = " + ACCOUNT,
        "guest ok = no", "read only = no", "browseable = no",
        "",
    ))


def provision(request):
    root = Path(request["root"])
    require_root(root, request["root_identity"])
    allocation = request["allocation"]
    account = pwd.getpwnam(ACCOUNT)
    for name in ("private", "lock", "state", "cache", "pid", "rpc", "logs"):
        (root / name).mkdir(mode=0o700)
    for kind in ("smb", "dav"):
        destination = root / kind
        destination.mkdir(mode=0o755)
        for path, data in dataset(allocation, kind).items():
            if not path:
                continue
            target = destination / path
            if data is None:
                target.mkdir(mode=0o755)
            else:
                with target.open("xb") as stream:
                    stream.write(data)
                target.chmod(0o644)
        for path in (destination, *destination.rglob("*")):
            os.chown(path, account.pw_uid, account.pw_gid)
    # Servers run inside admitted root probe custody. The unprivileged SMB
    # worker needs traverse access; private credential/key state stays 0700.
    root.chmod(0o755)
    config = root / "smb.conf"
    atomic_file.write_text(config, samba_config(root))
    expires = time.monotonic() + request["seconds"]

    def run(args, *, input=None):
        remaining = expires - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("network fixture provisioning exhausted its inherited deadline")
        subprocess.run(args, input=input, check=True, stdout=subprocess.DEVNULL,
                       stderr=subprocess.DEVNULL, timeout=remaining)

    run([request["programs"]["smbpasswd"], "-c", str(config), "-s", "-a", ACCOUNT],
        input=(PASSWORD + "\n" + PASSWORD + "\n").encode())
    generate_tls(root, allocation, request["programs"]["openssl"], run)
    tls = root / "private"
    return {"allocation": allocation, "root_identity": identity(root),
            "trees": {kind: snapshot_tree(root / kind) for kind in ("smb", "dav")},
            "ca_sha256": hashlib.sha256((tls / "ca.crt").read_bytes()).hexdigest()}


def generate_tls(root, allocation, openssl, run):
    tls = Path(root) / "private"
    run([openssl, "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-sha256", "-days", "2",
         "-subj", "/CN=SeedDesk fixture CA " + allocation,
         "-addext", "basicConstraints=critical,CA:TRUE",
         "-addext", "keyUsage=critical,keyCertSign,cRLSign",
         "-keyout", str(tls / "ca.key"), "-out", str(tls / "ca.crt")])
    run([openssl, "req", "-newkey", "rsa:2048", "-nodes", "-sha256",
         "-subj", "/CN=127.0.0.1", "-keyout", str(tls / "server.key"),
         "-out", str(tls / "server.csr")])
    atomic_file.write_text(tls / "server.ext", "subjectAltName=IP:127.0.0.1\nbasicConstraints=critical,CA:FALSE\n"
                                     "keyUsage=critical,digitalSignature,keyEncipherment\n"
                                     "extendedKeyUsage=serverAuth\n")
    run([openssl, "x509", "-req", "-sha256", "-days", "2", "-in", str(tls / "server.csr"),
         "-CA", str(tls / "ca.crt"), "-CAkey", str(tls / "ca.key"), "-CAcreateserial",
         "-extfile", str(tls / "server.ext"), "-out", str(tls / "server.crt")])
    for path in tls.iterdir():
        path.chmod(0o600)


def dav_path(target):
    parsed = urlsplit(target)
    if parsed.scheme or parsed.netloc or parsed.query or parsed.fragment:
        raise ValueError("DAV fixture accepts only an origin-form path")
    path = unquote_to_bytes(parsed.path).decode("utf-8", "strict")
    if path == "/dav":
        return ""
    if not path.startswith("/dav/"):
        raise ValueError("path outside the owned DAV root")
    path = path[len("/dav/"):].removesuffix("/")
    if path and any(part in {"", ".", ".."} or "\\" in part or "\x00" in part
                    for part in path.split("/")):
        raise ValueError("non-canonical DAV fixture path")
    return path


def multistatus(tree, relative, depth):
    if relative not in tree or depth not in {"0", "1"}:
        raise ValueError("unknown DAV node or unsupported depth")
    names = [relative]
    if depth == "1" and tree[relative]["kind"] == "directory":
        prefix = relative + "/" if relative else ""
        names.extend(sorted(path for path in tree if path.startswith(prefix)
                            and path != relative and "/" not in path[len(prefix):]))
    root = ET.Element("{DAV:}multistatus")
    for name in names:
        value = tree[name]
        collection = value["kind"] == "directory"
        response = ET.SubElement(root, "{DAV:}response")
        ET.SubElement(response, "{DAV:}href").text = "/dav/" + quote(name, safe="/") + (
            "/" if collection and name else "")
        propstat = ET.SubElement(response, "{DAV:}propstat")
        props = ET.SubElement(propstat, "{DAV:}prop")
        ET.SubElement(props, "{DAV:}displayname").text = name.rsplit("/", 1)[-1] or "dav"
        resource = ET.SubElement(props, "{DAV:}resourcetype")
        if collection:
            ET.SubElement(resource, "{DAV:}collection")
        else:
            data = bytes.fromhex(value["hex"])
            ET.SubElement(props, "{DAV:}getcontentlength").text = str(len(data))
            ET.SubElement(props, "{DAV:}getcontenttype").text = "application/octet-stream"
            ET.SubElement(props, "{DAV:}getetag").text = '"' + hashlib.sha256(data).hexdigest() + '"'
        ET.SubElement(props, "{DAV:}getlastmodified").text = "Thu, 01 Jan 1970 00:00:00 GMT"
        ET.SubElement(propstat, "{DAV:}status").text = "HTTP/1.1 200 OK"
    return ET.tostring(root, encoding="utf-8", xml_declaration=True)


def dav_handler(tree, request_seconds):
    expected_auth = "Basic " + base64.b64encode((ACCOUNT + ":" + PASSWORD).encode()).decode()

    class DavHandler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def setup(self):
            super().setup()
            self.connection.settimeout(request_seconds)

        def log_message(self, *args):
            # Authentication headers and URL request strings never enter logs.
            pass

        def reply(self, status, body=b"", *, headers=()):
            self.send_response(status)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            for name, value in headers:
                self.send_header(name, value)
            self.end_headers()
            self.close_connection = True
            if self.command != "HEAD" and body:
                self.wfile.write(body)

        def authenticated_path(self):
            if not hmac.compare_digest(self.headers.get("Authorization", ""), expected_auth):
                self.reply(401, headers=(("WWW-Authenticate", 'Basic realm="SeedDesk run fixture"'),))
                return None
            try:
                path = dav_path(self.path)
            except (ValueError, UnicodeError):
                self.reply(400)
                return None
            if path not in tree:
                self.reply(404)
                return None
            return path

        def do_OPTIONS(self):
            self.reply(200, headers=(("DAV", "1"), ("Allow", "OPTIONS, HEAD, GET, PROPFIND")))

        def do_PROPFIND(self):
            path = self.authenticated_path()
            if path is None:
                return
            depth = self.headers.get("Depth", "infinity")
            if depth not in {"0", "1"}:
                self.reply(403)
                return
            self.reply(207, multistatus(tree, path, depth),
                       headers=(("Content-Type", "application/xml; charset=utf-8"),))

        def do_GET(self):
            path = self.authenticated_path()
            if path is None:
                return
            value = tree[path]
            if value["kind"] != "file":
                self.reply(405)
                return
            body = bytes.fromhex(value["hex"])
            self.reply(200, body, headers=(("Content-Type", "application/octet-stream"),
                                          ("ETag", '"' + hashlib.sha256(body).hexdigest() + '"')))

        do_HEAD = do_GET

    return DavHandler


class DavServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = False

    def handle_error(self, request, client_address):
        # A deliberately refused TLS peer can close mid-response. Neither its
        # exception nor its request is business evidence or useful stderr.
        pass


def make_dav_server(root, tree, request_seconds):
    root = Path(root)
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    context.load_cert_chain(root / "private/server.crt", root / "private/server.key")
    server = DavServer(("127.0.0.1", 0), dav_handler(tree, request_seconds))
    try:
        # Handshake belongs to each bounded handler, not the accept loop. A
        # peer that sends no ClientHello cannot hold other clients/readiness.
        server.socket = context.wrap_socket(server.socket, server_side=True, do_handshake_on_connect=False)
    except BaseException:
        server.server_close()
        raise
    return server


def serve_dav(request, publish):
    root = Path(request["root"])
    require_root(root, request["root_identity"])
    tree = snapshot_tree(root / "dav")
    if tree != expected_tree(request["allocation"], "dav"):
        raise RuntimeError("DAV source differs from the run's exact dataset")
    server = make_dav_server(root, tree, request["seconds"])
    try:
        publish({"allocation": request["allocation"], "protocol": "dav", "port": server.server_port,
                 "pid": os.getpid(), "birth": process_birth(os.getpid())})
        server.serve_forever()
    finally:
        server.server_close()


def process_birth(pid):
    return int(Path("/proc/%d/stat" % pid).read_text().rsplit(")", 1)[1].split()[19])


def owned_listener(pid, birth, port):
    if process_birth(pid) != birth:
        raise RuntimeError("Samba listener process was replaced")
    sockets = set()
    for descriptor in Path("/proc/%d/fd" % pid).iterdir():
        try:
            link = os.readlink(descriptor)
        except FileNotFoundError:
            continue
        if link.startswith("socket:["):
            sockets.add(link[8:-1])
    for line in Path("/proc/net/tcp").read_text().splitlines()[1:]:
        fields = line.split()
        if fields[1] == "0100007F:%04X" % port and fields[3] == "0A" and fields[9] in sockets:
            return True
    return False


def serve_samba(request, publish):
    root = Path(request["root"])
    require_root(root, request["root_identity"])
    # Refuse an ambient listener; never treat its accepting a TCP connection
    # as readiness. Startup below separately proves the held smbd owns 445.
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", SMB_PORT))
    with (root / "logs/smbd-supervisor.log").open("xb") as log:
        child = subprocess.Popen([request["programs"]["smbd"], "--foreground", "--no-process-group",
                                  "--configfile=" + str(root / "smb.conf")],
                                 stdin=subprocess.DEVNULL, stdout=log, stderr=log)
        try:
            birth = process_birth(child.pid)
            expires = time.monotonic() + request["seconds"]
            while not owned_listener(child.pid, birth, SMB_PORT):
                if child.poll() is not None:
                    raise RuntimeError("the owned Samba server ended before listening")
                remaining = expires - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError("the owned Samba listener exhausted its inherited deadline")
                # Observer pacing only, never a readiness/pass criterion.
                select.select([], [], [], min(0.05, remaining))
            publish({"allocation": request["allocation"], "protocol": "smb", "port": SMB_PORT,
                     "pid": child.pid, "birth": birth})
            raise RuntimeError("the owned Samba server ended: " + str(child.wait()))
        finally:
            if child.poll() is None:
                child.kill()
            child.wait()


def change_trust(request, *, install):
    root = Path(request["root"])
    require_root(root, request["root_identity"])
    ca = (root / "private/ca.crt").read_bytes()
    if hashlib.sha256(ca).hexdigest() != request["ca_sha256"]:
        raise RuntimeError("the run's certificate authority changed")
    target = Path(request["trust_directory"]) / ("seeddesk-network-" + request["allocation"] + ".crt")
    custody = root / "private/trust-custody.json"
    if install:
        # O_EXCL refuses any pre-existing anchor; no ambient bytes are replaced.
        with target.open("xb") as stream:
            info = os.fstat(stream.fileno())
            atomic_file.write_text(custody, json.dumps({"path": str(target), "identity": [info.st_dev, info.st_ino]}))
            stream.write(ca)
        target.chmod(0o644)
    else:
        if not custody.exists():
            if target.exists() or target.is_symlink():
                raise RuntimeError("trust acquisition is uncertain; retaining an unowned anchor")
            return {"allocation": request["allocation"], "ca_sha256": request["ca_sha256"], "installed": False}
        retained = json.loads(custody.read_text())
        if retained.get("path") != str(target):
            raise RuntimeError("trust custody names another anchor")
        fd = os.open(target, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(fd, "rb") as stream:
            info = os.fstat(stream.fileno())
            if ([info.st_dev, info.st_ino] != retained.get("identity")
                    or not stat.S_ISREG(info.st_mode) or stream.read(len(ca) + 1) != ca):
                raise RuntimeError("refusing to remove a replaced test trust anchor")
        if [os.lstat(target).st_dev, os.lstat(target).st_ino] != [info.st_dev, info.st_ino]:
            raise RuntimeError("trust anchor changed before removal")
        target.unlink()
    subprocess.run(request["trust_refresh"], check=True, stdin=subprocess.DEVNULL,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=request["seconds"])
    if not install:
        custody.unlink()
    return {"allocation": request["allocation"], "ca_sha256": request["ca_sha256"], "installed": install}


def tls_baseline(request):
    """
    Proves fixture readiness separately from product refusal by verifying the held server is
    initially untrusted and then usable.
    Ensures wrong hostnames, expired material, and mere connection errors cannot count as the
    expected issuer refusal.
    """
    root = Path(request["root"])
    require_root(root, request["root_identity"])
    default = http.client.HTTPSConnection("127.0.0.1", request["port"],
                                          context=ssl.create_default_context(), timeout=request["seconds"])
    try:
        try:
            default.request("OPTIONS", "/dav/")
            default.getresponse()
        except ssl.SSLCertVerificationError as error:
            if error.verify_code not in {20, 21}:
                raise RuntimeError("fixture TLS failed for something other than its untrusted issuer") from error
        else:
            raise RuntimeError("the new run CA was already trusted by the guest")
    finally:
        default.close()
    trusted = http.client.HTTPSConnection("127.0.0.1", request["port"],
        context=ssl.create_default_context(cafile=str(root / "private/ca.crt")), timeout=request["seconds"])
    try:
        trusted.connect()
        peer = hashlib.sha256(trusted.sock.getpeercert(binary_form=True)).hexdigest()
        pem = (root / "private/server.crt").read_text()
        expected = hashlib.sha256(ssl.PEM_cert_to_DER_cert(pem)).hexdigest()
        if peer != expected:
            raise RuntimeError("the TLS readiness peer is not the owned server certificate")
        trusted.request("OPTIONS", "/dav/")
        response = trusted.getresponse()
        if response.status != 200 or response.getheader("DAV") != "1" or response.read() != b"":
            raise RuntimeError("the owned DAV server did not finish its readiness request")
    finally:
        trusted.close()
    return {"allocation": request["allocation"], "default_refused": True,
            "trusted_verified": True, "server_sha256": peer, "port": request["port"]}


def remove_root(request):
    root = Path(request["root"])
    require_root(root, request["root_identity"])
    shutil.rmtree(root)
    return {"allocation": request["allocation"], "removed": True}


def dispatch(request, publish):
    action = request["action"]
    if action == "prepare":
        publish(provision(request))
    elif action == "samba":
        serve_samba(request, publish)
    elif action == "dav":
        serve_dav(request, publish)
    elif action == "snapshot":
        require_root(request["root"], request["root_identity"])
        publish({"allocation": request["allocation"], "trees": {
            kind: snapshot_tree(Path(request["root"]) / kind) for kind in ("smb", "dav")}})
    elif action == "tls-baseline":
        publish(tls_baseline(request))
    elif action in {"install-ca", "remove-ca"}:
        publish(change_trust(request, install=action == "install-ca"))
    elif action == "remove-root":
        publish(remove_root(request))
    else:
        raise ValueError("unknown network fixture action")

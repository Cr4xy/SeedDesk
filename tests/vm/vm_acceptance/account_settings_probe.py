"""Private disposable-guest system witness; importing changes nothing and only CLI operations touch
resources. The root-only backup holds one shadow entry (never restoring unrelated accounts), and
PAM/passwd policies are only fingerprinted.
"""
from __future__ import annotations

import base64
from contextlib import contextmanager
import ctypes
import hashlib
import json
import os
from pathlib import Path
import pwd
import stat
import struct
import subprocess
import sys
import time
import zlib


OLD_PASSWORD = "Test123"
NEW_PASSWORD = "SeedDesk-fixture-7Q!"
REAL_NAME = "SeedDesk Account Fixture"
DENIED_NAME = "SeedDesk Refused Account Fixture"
SERVICE = "org.freedesktop.Accounts"
MANAGED_ICON = Path("/var/lib/AccountsService/icons/seedtest")
INTERFACE = SERVICE + ".User"
OWN_DATA_ACTION = "org.freedesktop.accounts.change-own-user-data"
UNLOCK_PATHS = ("@PAM_SERVICE_PATH@", "@VENDOR_PAM_SERVICE_PATH@", "@PRIVATE_PAM_SERVICE_PATH@")
POLICY_CHECKER = "@CONTROLLER_PATH@"


def png():
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 4, 4, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress((b"\0" + bytes((48, 116, 202)) * 4) * 4))
            + chunk(b"IEND", b""))


def fingerprint(path):
    info = path.stat()
    if not stat.S_ISREG(info.st_mode) or info.st_uid != 0 or info.st_mode & 0o022:
        raise RuntimeError("account fixture requires a protected installed file")
    return dict(digest=hashlib.sha256(path.read_bytes()).hexdigest(),
                mode=stat.S_IMODE(info.st_mode), uid=info.st_uid, gid=info.st_gid)


def shadow_entry(text):
    rows = [line for line in text.splitlines(keepends=True) if line.startswith("seedtest:")]
    if len(rows) != 1 or len(rows[0].rstrip("\n").split(":")) != 9:
        raise RuntimeError("account fixture requires one local disposable shadow entry")
    return rows[0]


def restored_shadow(current, original):
    shadow_entry(current)
    if shadow_entry(original) != original:
        raise RuntimeError("account fixture backup contains another account")
    return "".join(original if row.startswith("seedtest:") else row
                   for row in current.splitlines(keepends=True))


def select_unlock_policy(paths=None, *, owner=0, boundary=Path("/")):
    """Presence follows production precedence; unsafe overrides never fall back. Pins the exact
    protected file loaded by the installed PAM helper; explicit roots/owners allow filesystem-only
    tests.
    """
    paths = tuple(Path(path) for path in (UNLOCK_PATHS if paths is None else paths))
    for index, path in enumerate(paths):
        try:
            info = path.lstat()
        except FileNotFoundError:
            if index < 2:
                continue
            raise RuntimeError("the installed private unlock policy is missing") from None
        if (not path.is_absolute() or not path.is_relative_to(boundary)
                or not stat.S_ISREG(info.st_mode) or info.st_uid != owner or info.st_mode & 0o022
                or not 0 < info.st_size <= 65536):
            raise RuntimeError("the selected installed unlock policy is unsafe or empty")
        for parent in path.parents:
            metadata = parent.lstat()
            if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != owner or metadata.st_mode & 0o022:
                raise RuntimeError("the selected installed unlock policy has an unsafe parent")
            if parent == boundary:
                break
        content = path.read_bytes()
        current = path.lstat()
        if (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns) != (
                current.st_dev, current.st_ino, current.st_size, current.st_mtime_ns):
            raise RuntimeError("the selected installed unlock policy changed during selection")
        return dict(source=("administrator", "vendor", "private")[index], path=str(path),
            confdir=str(path.parent) if index == 2 else None,
            fingerprint=dict(device=info.st_dev, inode=info.st_ino, uid=info.st_uid,
                gid=info.st_gid, mode=stat.S_IMODE(info.st_mode), digest=hashlib.sha256(content).hexdigest()))
    raise RuntimeError("no installed unlock policy was selected")


def registered_system_bus(gio, glib, timeout_msec):
    """Creates a dedicated system-bus connection whose Hello obeys timeout_msec (GDBus's shared
    connection uses a 25s default). Duplicated from guest_bus.registered_connection because this
    file is sent whole.
    """
    bus = gio.DBusConnection.new_for_address_sync(gio.dbus_address_get_for_bus_sync(gio.BusType.SYSTEM, None),
                                                  gio.DBusConnectionFlags.AUTHENTICATION_CLIENT, None, None)
    name, = bus.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "Hello", None,
                          glib.VariantType.new("(s)"), gio.DBusCallFlags.NONE, timeout_msec, None).unpack()
    return bus, name


class GuestAccountSystem:
    def __init__(self, seconds):
        if os.geteuid() != 0:
            raise RuntimeError("account witness requires guest fixture authority")
        self.account = pwd.getpwnam("seedtest")
        if (self.account.pw_uid <= 0 or self.account.pw_dir != "/home/seedtest"
                or pwd.getpwuid(self.account.pw_uid).pw_name != "seedtest"):
            raise RuntimeError("account fixture refuses a non-disposable account")
        self.expires = time.monotonic() + seconds
        from gi.repository import Gio, GLib
        self.gio, self.glib = Gio, GLib
        self._bus = self._path = self._unique_name = None

    @property
    def bus(self):
        if self._bus is None:
            self._bus, self._unique_name = registered_system_bus(self.gio, self.glib, self.milliseconds())
        return self._bus

    @property
    def unique_name(self):
        self.bus
        return self._unique_name

    def milliseconds(self):
        remaining = self.expires - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("account fixture system service stopped progressing")
        return max(1, min(2147483647, int(remaining * 1000)))

    @property
    def path(self):
        if self._path is None:
            self._path = self.call("/org/freedesktop/Accounts", SERVICE, "FindUserById",
                                  "(x)", (self.account.pw_uid,), "(o)")[0]
        return self._path

    @contextmanager
    def cleanup_share(self, remaining):
        parent = self.expires
        self.expires = time.monotonic() + max(0, parent - time.monotonic()) / remaining
        try:
            yield
        finally:
            self.expires = parent

    def call(self, path, interface, member, signature, values, reply):
        milliseconds = self.milliseconds()
        return self.bus.call_sync(SERVICE, path, interface, member,
            self.glib.Variant(signature, values), self.glib.VariantType.new(reply),
            self.gio.DBusCallFlags.NONE, milliseconds, None).unpack()

    def profile(self):
        values = self.call(self.path, "org.freedesktop.DBus.Properties", "GetAll", "(s)", (INTERFACE,), "(a{sv})")[0]
        profile = {key: values[key] for key in ("Uid", "UserName", "RealName", "IconFile")}
        if profile["Uid"] != self.account.pw_uid or profile["UserName"] != "seedtest":
            raise RuntimeError("AccountsService returned another account")
        return profile

    def set_profile(self, key, value):
        member = {"RealName": "SetRealName", "IconFile": "SetIconFile"}[key]
        self.call(self.path, INTERFACE, member, "(s)", (value,), "()")

    def policies(self):
        policy = next((path for path in (Path("/etc/pam.d/passwd"), Path("/usr/lib/pam.d/passwd"))
                       if path.exists()), None)
        if policy is None:
            raise RuntimeError("installed passwd has no PAM policy")
        return {**{str(path): fingerprint(path) for path in (Path("/usr/bin/passwd"), policy)},
                "selected-unlock-policy": self.unlock_policy()}

    def unlock_policy(self):
        return select_unlock_policy()

    def validate_unlock_policy(self, selected):
        # Reuse the installed helper's complete readability/include/module
        # validation, under the session account's actual credentials. It starts
        # no PAM transaction and changes no policy. Its child shares probe custody.
        remaining = self.expires - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("installed unlock-policy validation stopped progressing")
        result = subprocess.run((POLICY_CHECKER, "--seeddesk-unlock-check", str(self.account.pw_uid), "installed"),
            stdin=subprocess.DEVNULL, capture_output=True, check=False, close_fds=True,
            env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"}, cwd="/", timeout=remaining,
            user=self.account.pw_uid, group=self.account.pw_gid,
            extra_groups=os.getgrouplist(self.account.pw_name, self.account.pw_gid))
        if result.returncode != 0:
            # This is the password-free checker, so its bounded diagnostics
            # contain policy errors rather than a PAM conversation or secrets.
            detail = result.stderr.decode("utf-8", errors="replace")[:2048]
            raise RuntimeError("the installed unlock-policy checker refused: " + detail)
        if self.unlock_policy() != selected:
            raise RuntimeError("the installed helper changed the selected unlock policy")

    def read_shadow(self):
        return shadow_entry(Path("/etc/shadow").read_text())

    def restore_shadow(self, original):
        libc = ctypes.CDLL(None, use_errno=True)
        if libc.lckpwdf() != 0:
            raise RuntimeError("could not acquire the guest password-file lock")
        try:
            path = Path("/etc/shadow")
            info = path.stat()
            text = restored_shadow(path.read_text(), original)
            temporary = path.with_name(".seeddesk-account-shadow-" + str(os.getpid()))
            try:
                with temporary.open("x") as stream:
                    os.fchmod(stream.fileno(), stat.S_IMODE(info.st_mode))
                    os.fchown(stream.fileno(), info.st_uid, info.st_gid)
                    stream.write(text)
                temporary.replace(path)
            finally:
                temporary.unlink(missing_ok=True)
        finally:
            libc.ulckpwdf()

    def authorization(self, pid, start_ticks):
        def check_birth():
            fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
            if int(fields[19]) != start_ticks or Path(f"/proc/{pid}").stat().st_uid != self.account.pw_uid:
                raise RuntimeError("profile denial belongs to another process incarnation")
        def bus_call(destination, path, interface, member, parameters, reply):
            remaining = self.expires - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("PolicyKit decision stopped progressing")
            return self.bus.call_sync(destination, path, interface, member, parameters,
                self.glib.VariantType.new(reply), self.gio.DBusCallFlags.NONE,
                max(1, min(2147483647, int(remaining * 1000))), None).unpack()
        check_birth()
        bus = "org.freedesktop.DBus"
        names = bus_call(bus, "/org/freedesktop/DBus", bus, "ListNames", None, "(as)")[0]
        subjects, outcomes = [], []
        for name in sorted(name for name in names if name.startswith(":")):
            try:
                owner = bus_call(bus, "/org/freedesktop/DBus", bus, "GetConnectionUnixProcessID",
                                 self.glib.Variant("(s)", (name,)), "(u)")[0]
            except self.glib.Error as error:
                if self.gio.DBusError.get_remote_error(error) == "org.freedesktop.DBus.Error.NameHasNoOwner":
                    continue  # An unrelated short-lived connection ended.
                raise
            if owner != pid:
                continue
            # AccountsService constructs exactly this subject from its caller's
            # unique sender. Query every currently live connection of this
            # process: no unix-process alias can bypass cached bus-subject auth.
            subject = ("system-bus-name", {"name": self.glib.Variant("s", name)})
            result = bus_call("org.freedesktop.PolicyKit1", "/org/freedesktop/PolicyKit1/Authority",
                "org.freedesktop.PolicyKit1.Authority", "CheckAuthorization",
                self.glib.Variant("((sa{sv})sa{ss}us)", (subject, OWN_DATA_ACTION, {}, 0, "")),
                "((bba{ss}))")[0]
            subjects.append(name)
            outcomes.append("allowed" if result[0] else "challenge" if result[1] else "denied")
        check_birth()
        if not subjects:
            raise RuntimeError("the owned Settings process has no live system-bus connection")
        decision = outcomes[0] if len(set(outcomes)) == 1 else "mixed"
        return dict(decision=decision, subjects=subjects, pid=pid, start_ticks=start_ticks)

    def rule_subject_authorization(self):
        # A fresh noninteractive system-bus subject has no cached grant and
        # exercises the rule's exact user/action predicate after Settings ends.
        _drop_guest_credentials(self.account)
        if self._bus is not None:
            raise RuntimeError("policy-removal witness inherited another credential's bus")
        name = self.unique_name
        subject = ("system-bus-name", {"name": self.glib.Variant("s", name)})
        remaining = self.expires - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("policy-removal witness stopped progressing")
        reply = self.bus.call_sync("org.freedesktop.PolicyKit1", "/org/freedesktop/PolicyKit1/Authority",
            "org.freedesktop.PolicyKit1.Authority", "CheckAuthorization",
            self.glib.Variant("((sa{sv})sa{ss}us)", (subject, OWN_DATA_ACTION, {}, 0, "")),
            self.glib.VariantType.new("((bba{ss}))"), self.gio.DBusCallFlags.NONE,
            max(1, min(2147483647, int(remaining * 1000))), None).unpack()[0]
        return dict(decision="allowed" if reply[0] else "challenge" if reply[1] else "denied", uid=os.geteuid())


def denial_path(allocation):
    return Path("/etc/polkit-1/rules.d/00-seeddesk-account-settings-" + allocation + ".rules")


def denial_rule():
    return ('polkit.addRule(function(action, subject) {\n'
            '  if (subject.user == "seedtest" && action.id == "' + OWN_DATA_ACTION + '")\n'
            '    return polkit.Result.NO;\n'
            '});\n')


def install_denial(allocation):
    path = denial_path(allocation)
    staged = path.with_suffix(".pending")
    with staged.open("x") as stream:
        os.fchmod(stream.fileno(), 0o644)
        stream.write(denial_rule())
    # PolicyKit only discovers the complete .rules name. A partially written
    # rule can never race its directory monitor; refuse an existing final name.
    os.link(staged, path)
    staged.unlink()


def remove_denial(allocation):
    path = denial_path(allocation)
    path.unlink(missing_ok=True)
    path.with_suffix(".pending").unlink(missing_ok=True)


def save(root, value):
    path = root / "original.json"
    with path.with_suffix(".new").open("x") as stream:
        os.fchmod(stream.fileno(), 0o600)
        json.dump(value, stream)
    path.with_suffix(".new").replace(path)


def picture_path(root, home):
    return Path(home) / (root.name + "-picture") / "picture.png"


def remove_picture_fixture(root, home):
    public = picture_path(root, home)
    public.unlink(missing_ok=True)
    if public.parent.exists():
        public.parent.rmdir()  # Unexpected entries make cleanup fail visibly.


def prepare(system, root, allocation):
    root.mkdir(mode=0o700)
    profile = system.profile()
    icon = Path(profile["IconFile"]) if profile["IconFile"] else None
    # Own the original picture bytes before SetIconFile can replace its cache.
    original_icon = None
    if icon is not None:
        # An unset account reports its default .face path even without a file.
        # The fixture never writes or removes the home-directory path. A
        # later reset may report either this absent default or an empty path.
        default = Path(system.account.pw_dir) / ".face"
        if icon == default and not os.path.lexists(icon):
            pass
        elif icon != MANAGED_ICON:
            raise RuntimeError("disposable account icon is not in its restorable managed cache")
        else:
            if not icon.is_file() or icon.stat().st_size > 1024 * 1024:
                raise RuntimeError("original account picture is not a bounded regular file")
            original_icon = base64.b64encode(icon.read_bytes()).decode("ascii")
    original = dict(allocation=allocation, profile=profile, icon=original_icon,
                    shadow=system.read_shadow(), policies=system.policies())
    save(root, original)
    # Applications mask /run with their private runtime. Their shared account
    # home carries this one-entry image directory; the backup stays root-only.
    public = picture_path(root, system.account.pw_dir)
    public.parent.mkdir(mode=0o755)
    public.parent.chmod(0o755)
    with public.open("xb") as stream:
        os.fchmod(stream.fileno(), 0o644)
        stream.write(png())
    return dict(profile=profile, photo=str(public), policies=original["policies"])


def read_saved(root, allocation):
    value = json.loads((root / "original.json").read_text())
    if value["allocation"] != allocation:
        raise RuntimeError("account backup belongs to another allocation")
    return value


def profile_receipt(system, root, allocation):
    original = read_saved(root, allocation)
    profile = system.profile()
    icon = Path(profile["IconFile"]) if profile["IconFile"] else None
    return dict(profile=profile, picture_matches=bool(icon and icon.is_file() and picture_matches(icon)),
                policies_unchanged=system.policies() == original["policies"])


def picture_matches(path, load=None):
    # Settings legitimately converts/scales imported images. Compare decoded
    # fixture pixels rather than an encoder's PNG compression or metadata.
    if path.stat().st_size > 1024 * 1024:
        return False
    if load is None:
        from gi.repository import GdkPixbuf
        load = GdkPixbuf.Pixbuf.new_from_file
    image = load(str(path))
    width, height = image.get_width(), image.get_height()
    channels, stride = image.get_n_channels(), image.get_rowstride()
    if not 0 < width <= 512 or not 0 < height <= 512 or channels not in (3, 4):
        return False
    pixels = image.get_pixels()
    expected = bytes((48, 116, 202, 255)[:channels])
    return all(pixels[y * stride + x * channels:y * stride + (x + 1) * channels] == expected
               for y in range(height) for x in range(width))


def restore(system, root, allocation):
    """Try every owned resource even if another restoration fails."""
    saved = read_saved(root, allocation)
    failures = []
    def restore_name():
        if system.profile()["RealName"] != saved["profile"]["RealName"]:
            system.set_profile("RealName", saved["profile"]["RealName"])
    actions = (
        ("authorization-rule", lambda: remove_denial(allocation)),
        ("name", restore_name),
        ("picture", lambda: restore_picture(system, root, saved)),
        ("password", lambda: system.restore_shadow(saved["shadow"])),
    )
    for index, (name, operation) in enumerate(actions):
        try:
            with system.cleanup_share(len(actions) - index + 1):
                operation()
        except BaseException as error:
            failures.append(name + ":" + type(error).__name__)
    try:
        current = system.profile()
        for key, expected in saved["profile"].items():
            if current.get(key) != expected:
                # AccountsService initializes IconFile to ~/.face while SetIconFile("") clears it to
                # "" on Noble; treat both as equivalent only when neither ~/.face nor MANAGED_ICON
                # exists, keeping all other paths and backups exact.
                default = Path(system.account.pw_dir) / ".face"
                if (key == "IconFile" and saved["icon"] is None
                        and {expected, current.get(key)} <= {"", str(default)}
                        and not os.path.lexists(default) and not os.path.lexists(MANAGED_ICON)):
                    continue
                failures.append("restoration-mismatch:" + key)
        if system.read_shadow() != saved["shadow"]:
            failures.append("restoration-mismatch:password")
        if system.policies() != saved["policies"] or denial_path(allocation).exists():
            failures.append("restoration-mismatch:policy")
    except BaseException as error:
        failures.append("verification:" + type(error).__name__)
    receipt = dict(restored=not failures, failures=failures)
    # A failure keeps the protected original for diagnosis; no hash or secret
    # enters the public receipt or the retained host artifacts.
    if not failures:
        remove_picture_fixture(root, system.account.pw_dir)
        (root / "icon-original.png").unlink(missing_ok=True)
        (root / "original.json").unlink()
        root.rmdir()
    return receipt


def restore_picture(system, root, saved):
    icon = saved["profile"]["IconFile"]
    if saved["icon"] is None and system.profile()["IconFile"] == icon:
        return
    if saved["icon"] is not None:
        # SetIconFile may copy back onto the same cached path. Supply retained
        # bytes from another file, then verify the original service path too.
        source = root / "icon-original.png"
        staged = source.with_suffix(".pending")
        staged.write_bytes(base64.b64decode(saved["icon"]))  # atomic-write: exempt staged sibling, replace publishes it whole
        staged.replace(source)
        system.set_profile("IconFile", str(source))
        if Path(icon).read_bytes() != base64.b64decode(saved["icon"]):
            raise RuntimeError("account picture restoration changed its original bytes")
    else:
        system.set_profile("IconFile", "")


def _drop_guest_credentials(account):
    os.initgroups(account.pw_name, account.pw_gid)
    os.setgid(account.pw_gid)
    os.setuid(account.pw_uid)


def _start_unlock_pam(pam, selected, username, conversation, handle):
    if selected["source"] == "private":
        pam.pam_start_confdir.argtypes = [ctypes.c_char_p, ctypes.c_char_p, type(conversation),
                                         ctypes.c_char_p, type(handle)]
        return pam.pam_start_confdir(b"seeddesk-unlock", username, conversation,
                                    os.fsencode(selected["confdir"]), handle)
    if selected["source"] not in ("administrator", "vendor"):
        raise RuntimeError("PAM entry requires a validated installed service selection")
    pam.pam_start.argtypes = [ctypes.c_char_p, ctypes.c_char_p, type(conversation), type(handle)]
    return pam.pam_start(b"seeddesk-unlock", username, conversation, handle)


def authenticate(system, password):
    """Exercises the unchanged installed unlock PAM stack as the disposable account; a changed
    shadow hash or GUI message alone cannot prove password unlock authentication changed.
    """
    account = system.account
    selected = system.unlock_policy()
    system.validate_unlock_policy(selected)
    _drop_guest_credentials(account)
    if system.unlock_policy() != selected:
        raise RuntimeError("the selected installed unlock policy changed across the credential drop")
    class Message(ctypes.Structure):
        _fields_ = [("style", ctypes.c_int), ("text", ctypes.c_char_p)]
    class Response(ctypes.Structure):
        _fields_ = [("text", ctypes.c_void_p), ("code", ctypes.c_int)]
    callback_type = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_int,
        ctypes.POINTER(ctypes.POINTER(Message)), ctypes.POINTER(ctypes.POINTER(Response)), ctypes.c_void_p)
    class Conversation(ctypes.Structure):
        _fields_ = [("callback", callback_type), ("data", ctypes.c_void_p)]
    libc = ctypes.CDLL(None)
    libc.calloc.argtypes, libc.calloc.restype = [ctypes.c_size_t, ctypes.c_size_t], ctypes.c_void_p
    libc.strdup.argtypes, libc.strdup.restype = [ctypes.c_char_p], ctypes.c_void_p
    prompts = []
    @callback_type
    def converse(count, messages, responses, _data):
        if count < 1 or count > 8:
            return 19  # PAM_CONV_ERR
        memory = libc.calloc(count, ctypes.sizeof(Response))
        if not memory:
            return 19
        rows = ctypes.cast(memory, ctypes.POINTER(Response))
        for index in range(count):
            style = messages[index].contents.style
            if style == 1:  # PAM_PROMPT_ECHO_OFF
                prompts.append(style)
                rows[index].text = libc.strdup(password.encode())
            elif style not in (3, 4):  # errors and informational messages
                libc.free(ctypes.c_void_p(memory))
                return 19
        responses[0] = rows
        return 0
    pam = ctypes.CDLL("libpam.so.0")
    handle = ctypes.c_void_p()
    conversation = Conversation(converse, None)
    pam.pam_authenticate.argtypes = [ctypes.c_void_p, ctypes.c_int]
    pam.pam_end.argtypes = [ctypes.c_void_p, ctypes.c_int]
    status = _start_unlock_pam(pam, selected, b"seedtest", ctypes.pointer(conversation), ctypes.pointer(handle))
    if status != 0:
        raise RuntimeError("installed authentication PAM service refused to start")
    try:
        status = pam.pam_authenticate(handle, 0)
    finally:
        pam.pam_end(handle, status)
    if prompts != [1] or status not in (0, 7):
        raise RuntimeError("installed PAM did not produce one password authentication result")
    return dict(result="accepted" if status == 0 else "rejected", prompts=1, uid=os.geteuid())


def main(*, emit=None):
    command, allocation, seconds, *arguments = sys.argv[1:]
    if len(allocation) != 32 or any(character not in "0123456789abcdef" for character in allocation):
        raise RuntimeError("invalid disposable account allocation")
    root = Path("/run/seeddesk-account-settings-" + allocation)
    system = GuestAccountSystem(float(seconds))
    if command == "prepare":
        result = prepare(system, root, allocation)
    elif command == "profile":
        result = profile_receipt(system, root, allocation)
    elif command in ("old-password", "new-password"):
        saved = read_saved(root, allocation)  # custody before dropping fixture authority
        if system.policies() != saved["policies"]:
            raise RuntimeError("the installed password/PAM policies changed before authentication")
        result = authenticate(system, OLD_PASSWORD if command == "old-password" else NEW_PASSWORD)
    elif command == "deny":
        read_saved(root, allocation)
        install_denial(allocation)
        result = dict(rule_installed=True)
    elif command == "authorization":
        read_saved(root, allocation)
        result = system.authorization(*(int(value) for value in arguments))
    elif command == "rule-subject":
        read_saved(root, allocation)
        result = system.rule_subject_authorization()
    elif command == "remove-denial":
        read_saved(root, allocation)
        remove_denial(allocation)
        result = dict(removed=not denial_path(allocation).exists())
    elif command == "restore":
        if (root / "original.json").exists():
            result = restore(system, root, allocation)
        elif arguments == ["1"]:
            raise RuntimeError("prepared Account fixture lost its protected backup")
        else:
            remove_picture_fixture(root, system.account.pw_dir)
            (root / "original.new").unlink(missing_ok=True)
            if root.exists():
                root.rmdir()
            result = dict(restored=True, failures=[])
    else:
        raise RuntimeError("unknown finite account fixture operation")
    record = dict(allocation=allocation, **result)
    if emit is None:
        print(json.dumps(record))
    else:
        emit(record)


if __name__ == "__main__":
    main(emit=globals().get("publish"))

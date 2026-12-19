"""Keep versioned SeedDesk Wayland protocol documents wire compatible."""

from pathlib import Path
import xml.etree.ElementTree as ET


class WaylandProtocolVersionError(RuntimeError):
    """A protocol edition changed an existing wire contract."""


def _interfaces(path: Path) -> dict[str, ET.Element]:
    try:
        document = ET.parse(path)
    except (OSError, ET.ParseError) as error:
        raise WaylandProtocolVersionError(f"cannot read protocol {path}: {error}") from error
    interfaces = document.getroot().findall("interface")
    names = [interface.attrib.get("name") for interface in interfaces]
    if None in names or len(names) != len(set(names)):
        raise WaylandProtocolVersionError(
            f"protocol {path} has a missing or repeated interface name"
        )
    return {str(name): interface for name, interface in zip(names, interfaces)}


def _version(value: str | None, label: str) -> int:
    try:
        version = int(value or "1")
    except ValueError as error:
        raise WaylandProtocolVersionError(f"{label} has a non-integer version") from error
    if version < 1:
        raise WaylandProtocolVersionError(f"{label} has version {version}, below 1")
    return version


def _wire_message(message: ET.Element, label: str) -> tuple[object, ...]:
    name = message.attrib.get("name")
    if name is None:
        raise WaylandProtocolVersionError(f"{label} has a message without a name")
    return (
        message.tag,
        name,
        _version(message.attrib.get("since"), f"{label} message {name!r}"),
        message.attrib.get("type"),
        tuple(
            (
                argument.attrib.get("name"),
                argument.attrib.get("type"),
                argument.attrib.get("interface"),
                argument.attrib.get("allow-null"),
                argument.attrib.get("enum"),
            )
            for argument in message.findall("arg")
        ),
    )


def _validate_message_order(path: Path, interfaces: dict[str, ET.Element]) -> None:
    for name, interface in interfaces.items():
        interface_version = _version(
            interface.attrib.get("version"), f"{path} interface {name!r}"
        )
        for kind in ("request", "event"):
            messages = interface.findall(kind)
            versions = [
                _version(
                    message.attrib.get("since"),
                    f"{path} interface {name!r} {kind} {message.attrib.get('name')!r}",
                )
                for message in messages
            ]
            if any(since > interface_version for since in versions):
                raise WaylandProtocolVersionError(
                    f"{path} interface {name!r} has a {kind} introduced after "
                    f"its version {interface_version}"
                )
            if versions != sorted(versions):
                raise WaylandProtocolVersionError(
                    f"{path} interface {name!r} inserts a later-version {kind} "
                    "before an older one; document order is wire opcode order"
                )


def validate_wayland_protocol_versions(root: Path) -> None:
    """Validate append-only evolution and shared client copies under `crates/apps/`; apps bind
    SeedDesk protocols through those crates instead of keeping private copies.
    """

    root = root.resolve()
    broker_paths = sorted((root / "protocols").glob("seeddesk-*.xml"))
    client_paths = sorted((root / "crates" / "apps").glob("*/seeddesk-*.xml"))
    broker_interfaces: dict[str, tuple[Path, dict[str, ET.Element]]] = {}

    for path in broker_paths:
        interfaces = _interfaces(path)
        _validate_message_order(path, interfaces)
        broker_interfaces[path.name] = (path, interfaces)
    for client_path in client_paths:
        client_interfaces = _interfaces(client_path)
        _validate_message_order(client_path, client_interfaces)
        if client_path.name not in broker_interfaces:
            raise WaylandProtocolVersionError(
                f"client protocol {client_path} has no broker protocol named {client_path.name}"
            )
        broker_path, current_interfaces = broker_interfaces[client_path.name]
        for name, client_interface in client_interfaces.items():
            if name not in current_interfaces:
                raise WaylandProtocolVersionError(
                    f"client protocol {client_path} has interface {name!r}, absent from {broker_path}"
                )
            current_interface = current_interfaces[name]
            client_version = _version(
                client_interface.attrib.get("version"),
                f"{client_path} interface {name!r}",
            )
            current_version = _version(
                current_interface.attrib.get("version"),
                f"{broker_path} interface {name!r}",
            )
            if client_version > current_version:
                raise WaylandProtocolVersionError(
                    f"client protocol {client_path} has interface {name!r} version "
                    f"{client_version}, newer than broker version {current_version}"
                )
            for kind in ("request", "event"):
                client_messages = [
                    _wire_message(message, f"{client_path} interface {name!r}")
                    for message in client_interface.findall(kind)
                ]
                current_messages = [
                    _wire_message(message, f"{broker_path} interface {name!r}")
                    for message in current_interface.findall(kind)
                    if _version(
                        message.attrib.get("since"),
                        f"{broker_path} interface {name!r} {kind}",
                    )
                    <= client_version
                ]
                if client_messages != current_messages:
                    raise WaylandProtocolVersionError(
                        f"client protocol {client_path} interface {name!r} version "
                        f"{client_version} has {kind} opcodes or signatures that differ "
                        f"from {broker_path}"
                    )

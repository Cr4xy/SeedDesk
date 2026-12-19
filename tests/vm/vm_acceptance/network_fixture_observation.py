"""Pure validators that reject stale, missing, or foreign evidence using NM unique owner/profile
versions sampled around kernel reads; they certify the evidence boundary, not product behavior or
concurrent-write causation.
"""
from __future__ import annotations

import ipaddress


IPV4_ADDRESS = "192.0.2.10/24"
IPV6_ADDRESS = "2001:db8:353::10/64"
IPV4_ROUTE = ("198.51.100.0", 24, "192.0.2.1", 77)
IPV6_ROUTE = ("2001:db8:354::", 64, "2001:db8:353::1", 88)
CREDENTIAL_ADDRESS = "192.0.2.22/24"


def positive_integer(value):
    return type(value) is int and value > 0


def validate_record(value, *, allocation, sequence, identity=None):
    keys = {"allocation", "sequence", "complete", "identity", "profiles", "device", "kernel", "policy"}
    if (type(value) is not dict or set(value) != keys
            or value["allocation"] != allocation
            or type(value["sequence"]) is not int or value["sequence"] != sequence
            or value["complete"] is not True):
        raise ValueError("NetworkManager evidence is missing, stale or foreign")
    current = value["identity"]
    if (type(current) is not dict
            or set(current) != {"owner", "pid", "birth", "ifindex", "root"}
            or type(current["owner"]) is not str or not current["owner"].startswith(":")
            or any(not positive_integer(current[key]) for key in ("pid", "birth", "ifindex"))
            or type(current["root"]) is not list or len(current["root"]) != 2
            or any(not positive_integer(part) for part in current["root"])
            or identity is not None and current != identity):
        raise ValueError("NetworkManager evidence has no retained daemon/interface incarnation")
    profiles = value["profiles"]
    if type(profiles) is not dict or set(profiles) != {"dummy", "credential"}:
        raise ValueError("NetworkManager evidence omitted a fixture profile")
    for profile in profiles.values():
        if (type(profile) is not dict
                or set(profile) != {"uuid", "path", "version", "saved", "ipv4", "ipv6", "secret_retained"}
                or type(profile["uuid"]) is not str
                or type(profile["path"]) is not str
                or not profile["path"].startswith("/org/freedesktop/NetworkManager/Settings/")
                or not positive_integer(profile["version"])
                or type(profile["saved"]) is not bool
                or profile["secret_retained"] is not None and type(profile["secret_retained"]) is not bool):
            raise ValueError("NetworkManager evidence has an incomplete saved profile")
        for family in ("ipv4", "ipv6"):
            config = profile[family]
            if (type(config) is not dict or set(config) != {"method", "addresses", "routes"}
                    or type(config["method"]) is not str
                    or type(config["addresses"]) is not list or type(config["routes"]) is not list):
                raise ValueError("NetworkManager evidence omitted complete IP settings")
    if (type(value["device"]) is not dict or type(value["kernel"]) is not dict
            or type(value["policy"]) is not dict):
        raise ValueError("NetworkManager evidence omitted a complete source")
    return value


def validate_profiles(value, expected):
    for kind, profile in expected.items():
        actual = value["profiles"][kind]
        if actual["uuid"] != profile["uuid"] or actual["path"] != profile["path"]:
            raise ValueError("NetworkManager evidence substituted a different profile")


def _addresses(values):
    if type(values) is not list:
        raise ValueError("missing complete address list")
    return {str(ipaddress.ip_interface(value)) for value in values}


def _routes(values):
    if type(values) is not list:
        raise ValueError("missing complete route list")
    result = set()
    for value in values:
        if (type(value) is not list or len(value) != 4
                or type(value[1]) is not int or type(value[2]) is not str or type(value[3]) is not int):
            raise ValueError("incomplete route evidence")
        network = ipaddress.ip_network(str(value[0]) + "/" + str(value[1]), strict=False)
        # NM IP4Config/IP6Config.RouteData (1.46.0) omits next-hop for direct routes: accept None
        # without poisoning the route list, while still requiring the explicit static gateway.
        # https://networkmanager.dev/docs/api/1.46.0/gdbus-org.freedesktop.NetworkManager.IP4Config.html
        next_hop = str(ipaddress.ip_address(value[2])) if value[2] else None
        result.add((str(network.network_address), network.prefixlen,
                    next_hop, value[3]))
    return result


def kernel_addresses(values, family):
    """iproute2 print_ifa_flags() emits address flags as JSON booleans (unlike link flags); also
    accept an explicit flags list, but never admit tentative or DAD-failed addresses as installed.
    """
    if type(values) is not list:
        raise ValueError("missing kernel address list")
    result = []
    for item in values:
        if item["family"] != family:
            continue
        if any(item.get(flag, False) or flag in item.get("flags", ()) for flag in ("tentative", "dadfailed")):
            continue
        result.append(str(ipaddress.ip_interface(item["local"] + "/" + str(item["prefixlen"]))))
    return result


def require_dummy_saved(value, *, previous_version):
    profile = value["profiles"]["dummy"]
    if not profile["saved"] or profile["version"] <= previous_version:
        raise ValueError("the edited profile has no newer saved settings")
    for family, address, route in (("ipv4", IPV4_ADDRESS, IPV4_ROUTE),
                                   ("ipv6", IPV6_ADDRESS, IPV6_ROUTE)):
        config = profile[family]
        if (config["method"] != "manual" or address not in _addresses(config.get("addresses"))
                or route not in _routes(config.get("routes"))):
            raise ValueError("the saved profile omitted the edited IP settings")


def require_installed(value, *, previous_version):
    require_dummy_saved(value, previous_version=previous_version)
    profile = value["profiles"]["dummy"]
    device, kernel = value["device"], value["kernel"]
    if (not profile["saved"] or profile["version"] <= previous_version
            or device.get("state") != 100 or device.get("uuid") != profile["uuid"]
            or device.get("profile_path") != profile["path"]
            or device.get("ifindex") != value["identity"]["ifindex"]
            or kernel.get("ifindex") != value["identity"]["ifindex"]):
        raise ValueError("the edited profile has no current completed activation")
    for family, address, route in (("ipv4", IPV4_ADDRESS, IPV4_ROUTE),
                                   ("ipv6", IPV6_ADDRESS, IPV6_ROUTE)):
        if profile[family]["method"] != "manual":
            raise ValueError("the saved profile did not retain the manual method")
        for source in (profile, device, kernel):
            config = source.get(family)
            if type(config) is not dict or address not in _addresses(config.get("addresses")):
                raise ValueError("a current source omitted the installed address")
            if route not in _routes(config.get("routes")):
                raise ValueError("a current source omitted the installed route")


def require_credential_saved(value, *, previous_version):
    profile = value["profiles"]["credential"]
    if (not profile["saved"] or profile["version"] <= previous_version
            or profile["ipv4"]["method"] != "manual"
            or CREDENTIAL_ADDRESS not in _addresses(profile["ipv4"]["addresses"])):
        raise ValueError("the IP-only edit has no newer saved settings")


def require_secret_retained(value, *, previous_version):
    require_credential_saved(value, previous_version=previous_version)
    if value["profiles"]["credential"]["secret_retained"] is not True:
        raise ValueError("the IP-only edit has no synthetic stored-secret retention proof")


def require_refused(value, before, *, profile):
    if value["policy"] != {"mode": "deny", "confirmed": True}:
        raise ValueError("the actual scoped Polkit refusal is unconfirmed")
    if (type(profile) is not str or profile not in {"dummy", "credential"}
            or type(value.get("profiles")) is not dict or type(before.get("profiles")) is not dict
            or type(value["profiles"].get(profile)) is not dict
            or type(before["profiles"].get(profile)) is not dict):
        raise ValueError("the refused save has no exact baseline target profile")
    # Complete record/seeded identity validation precedes this check. Automatic
    # changes to a different active profile cannot prove a denied target write.
    if value["profiles"][profile] != before["profiles"][profile]:
        raise ValueError("the refused save modified the real saved profile")

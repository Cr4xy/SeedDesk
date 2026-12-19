"""Bounded public resource identity, distinct from ownership of its lifetime."""
from dataclasses import dataclass


MAX_RESOURCE_BYTES = 4096
MAX_NAMESPACE_BYTES = 64
MAX_INCARNATION_BYTES = 128
RESOURCE_ROLES = frozenset({"row", "list-item", "preview", "background", "terminal", "button", "overlay"})


@dataclass(frozen=True)
class ResourceKey:
    namespace: str
    identity: str
    incarnation: str

    def __post_init__(self):
        values = (self.namespace, self.identity, self.incarnation)
        if any(type(value) is not str or not value
               or any(ord(char) < 32 or 127 <= ord(char) <= 159 for char in value)
               for value in values):
            raise ValueError("resource identity requires complete non-secret bounded text")
        lengths = tuple(len(value.encode("utf-8")) for value in values)
        if (lengths[0] > MAX_NAMESPACE_BYTES or lengths[2] > MAX_INCARNATION_BYTES
                or sum(lengths) > MAX_RESOURCE_BYTES
                or not "a" <= self.namespace[0] <= "z"
                or any(char not in "abcdefghijklmnopqrstuvwxyz0123456789.-"
                       for char in self.namespace)):
            raise ValueError("resource identity exceeds its bounds or has an invalid namespace")


def decode_resource(value):
    """Return complete identity or explicit unknown; malformed is never absence."""
    if (type(value) is not dict
            or set(value) != {"kind", "namespace", "identity", "incarnation", "complete"}
            or value["kind"] != "resource" or type(value["complete"]) is not bool
            or any(type(value[name]) is not str for name in ("namespace", "identity", "incarnation"))):
        raise ValueError("invalid provider resource observation")
    if not value["complete"]:
        if any(value[name] for name in ("namespace", "identity", "incarnation")):
            raise ValueError("incomplete resource observations cannot publish a partial identity")
        return None
    return ResourceKey(value["namespace"], value["identity"], value["incarnation"])

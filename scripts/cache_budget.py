"""Allocation budgets for the cache owner (never deletion authority); shared store publication has
no byte cap because refusing publication forced private per-target copies and multiplied disk
use—instead only reserved free space stops publication while the collector bounds unlinked records
by `record_bytes` and free-space pressure.
"""
import os
import stat

from cache_maintenance import document
from diagnostic_lifetime import Keep

GIB = 1024 ** 3
#: `record_bytes`: gates published ~8 GiB/hr (90% never restored), and 24h retention kept 215 GiB of
#: unlinked objects; 48 GiB covers ~4 hours at that rate.
DEFAULTS = dict(private_bytes=8 * GIB, pressure_free_percent=25,
                pressure_idle_seconds=86400, record_bytes=48 * GIB)
MAX_FILES = 1000000


def policy(cache):
    path = cache / 'budgets.json'
    if not path.exists():
        return DEFAULTS.copy()
    try:
        value = document(path, 4096)
    except (ValueError, TypeError, RecursionError):
        raise Keep('malformed cache budget policy') from None
    if (not isinstance(value, dict) or type(value.get('schema')) is not int or value['schema'] != 1
            or set(value) - {'schema', *DEFAULTS}
            or any(type(v) is not int or v < 0 for k, v in value.items() if k != 'schema')
            or value.get('pressure_free_percent', 0) > 100):
        raise Keep('unknown cache budget policy')
    return DEFAULTS | {k: v for k, v in value.items() if k in DEFAULTS}


def free_space(cache, limits):
    """Measure the shared store filesystem as an unprivileged writer (`f_bavail`); pressure triggers
    below `pressure_free_percent` free space, not from store size.
    """
    space = os.statvfs(cache)
    total = space.f_blocks * space.f_frsize
    available = space.f_bavail * space.f_frsize
    return dict(filesystem_bytes=total, available_bytes=available,
                pressure_free_percent=limits['pressure_free_percent'],
                under_pressure=available * 100 < limits['pressure_free_percent'] * total)


def allocated(paths, check=lambda: None, nested=lambda root, path: False):
    """Count allocated inodes once per root without following aliases or entering `nested(root,
    dir)` subtrees owned elsewhere; the inventory bound applies per root so one huge tree yields
    unknown rather than a partial count.
    """
    seen = set()
    total = 0
    for root in paths:
        count = 0
        stack = [root]
        while stack:
            check()
            path = stack.pop()
            info = path.lstat()
            key = (info.st_dev, info.st_ino)
            if key in seen:
                continue
            if path != root and stat.S_ISDIR(info.st_mode) and nested(root, path):
                continue
            seen.add(key)
            count += 1
            if count > MAX_FILES:
                raise Keep('cache budget inventory limit; allocation unknown')
            total += info.st_blocks * 512
            if stat.S_ISDIR(info.st_mode):
                stack.extend(path.iterdir())
    return total

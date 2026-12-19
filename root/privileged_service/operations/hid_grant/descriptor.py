"""Bounded, fail-closed classification of the kernel's HID report descriptor."""
from __future__ import annotations

MAX_DESCRIPTOR = 4096


def safe_report(data: bytes) -> bool:
    """Reject input/security-token usages anywhere, including mixed reports.

    This is deliberately a classifier, not a HID report decoder. All usage
    alternatives are checked, including extended usages and global push/pop.
    Unknown, long, incomplete or structurally ambiguous items fail closed.
    """
    if not data or len(data) > MAX_DESCRIPTOR:
        return False
    page, size, count = 0, 0, 0
    globals_stack = []
    collections = 0
    reports = 0
    delimiter = False
    minimum = None
    usages = []
    offset = 0

    def unsafe_usage(usage):
        usage_page = usage >> 16
        usage_id = usage & 0xffff
        return usage_page in (7, 0x0d, 0xf1d0) or (usage_page == 1 and usage_id in (1, 2, 6, 7))

    def unsafe_range(first, last):
        return unsafe_usage(first) or unsafe_usage(last) or (
            first >> 16 == 1 and any(first <= (1 << 16) | key <= last for key in (1, 2, 6, 7)))

    while offset < len(data):
        prefix = data[offset]
        offset += 1
        length = (0, 1, 2, 4)[prefix & 3]
        kind, tag = (prefix >> 2) & 3, prefix >> 4
        if prefix == 0xfe or kind == 3 or offset + length > len(data):
            return False
        value = int.from_bytes(data[offset:offset + length], "little")
        offset += length
        if kind == 1:
            if tag in (10, 11):
                if length:
                    return False
                if tag == 10:
                    if len(globals_stack) >= 16:
                        return False
                    globals_stack.append((page, size, count))
                elif not globals_stack:
                    return False
                else:
                    page, size, count = globals_stack.pop()
            elif tag <= 9 and length:
                if tag == 0:
                    if value > 0xffff or value in (7, 0x0d, 0xf1d0):
                        return False
                    page = value
                elif tag == 7:
                    size = value
                elif tag == 8 and not 1 <= value <= 255:
                    return False
                elif tag == 9:
                    count = value
            else:
                return False
        elif kind == 2:
            if tag in (0, 1, 2):
                if not length:
                    return False
                # A four-byte usage includes its page even when its high word
                # is zero. Normalize it before comparing a local usage range.
                usage = value if length == 4 else (page << 16) | value
                if unsafe_usage(usage):
                    return False
                if tag == 1:
                    if minimum is not None:
                        return False
                    minimum = (usage, length)
                elif tag == 2:
                    if minimum is None or usage < minimum[0] or usage >> 16 != minimum[0] >> 16 or length != minimum[1]:
                        return False
                    if unsafe_range(minimum[0], usage):
                        return False
                    usages.append((minimum[0], usage, length))
                    minimum = None
                else:
                    usages.append((usage, usage, length))
            elif tag == 10:
                if length != 1 or value not in (0, 1) or delimiter == bool(value):
                    return False
                delimiter = bool(value)
            elif tag not in (3, 4, 5, 7, 8, 9) or not length:
                return False
        else:
            if delimiter or minimum is not None:
                return False
            # Match hid_concatenate_last_usage_page: walking backwards, short
            # usages receive the final global page until one already has it.
            # Extended usages keep their explicitly encoded page. Intervals
            # avoid expanding a large local range just to classify its page.
            concatenate = True
            for first, last, width in reversed(usages):
                if width <= 2 and concatenate:
                    if first >> 16 == page:
                        concatenate = False
                    else:
                        first, last = (page << 16) | (first & 0xffff), (page << 16) | (last & 0xffff)
                if unsafe_range(first, last):
                    return False
            usages.clear()
            if tag == 10:
                if length != 1 or value > 6 or collections >= 16:
                    return False
                collections += 1
            elif tag == 12:
                if length or not collections:
                    return False
                collections -= 1
            elif tag in (8, 9, 11):
                if not length or not collections or not size or not count or size * count > 65536:
                    return False
                reports += 1
            else:
                return False
    return bool(reports) and not collections and not globals_stack and not delimiter and minimum is None and not usages

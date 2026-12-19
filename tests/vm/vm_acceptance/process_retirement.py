"""Whether one exact process has been reaped: a zombie is pending, and only the
disappearance of its exact birth proves it retired.
"""

from __future__ import annotations

import json
import shlex

from .application_operations import ProcessIdentity


def process_retired(guest, identity: ProcessIdentity) -> bool:
    """A zombie is pending; only exact birth disappearance proves reaping."""
    source = f'''import json
from pathlib import Path
try:
    fields = Path('/proc/{identity.pid}/stat').read_text().rsplit(')', 1)[1].split()
except (FileNotFoundError, ProcessLookupError):
    retired = True
else:
    retired = int(fields[19]) != {identity.start_ticks}
print(json.dumps(retired))
'''
    result = guest.ssh("python3 -c " + shlex.quote(source))
    value = json.loads(result.stdout)
    if type(value) is not bool:
        raise ValueError("reload process retirement has no explicit observation")
    return value

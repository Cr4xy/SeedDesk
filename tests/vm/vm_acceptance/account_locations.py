from pathlib import Path
import re
import seeddesk_locations

# Guest identity is fixed by every recipe; never resolve the builder's NSS home.
_LAYOUT = seeddesk_locations.RuntimeLocations(1000, Path("/home/seedtest"))

def resolve(name):
    if name == "CONTROLLER_PATH":
        return _LAYOUT.resolve("TRUSTED_CONTROLLER_PATH")
    if name == "TRUSTED_CONTROLLER_PATH":
        return "/var/lib/seeddesk/maintenance/seeddeskctl"
    return _LAYOUT.resolve(name)

def expand(template):
    return re.sub(r"@([A-Z][A-Z0-9_]*)@", lambda match: resolve(match[1]), template)

"""Account-side description of installed group records for footprint reporting."""
GROUPS = ("audio", "render")
RECORD = "/var/lib/seeddesk/host-device-groups-v1.json"
FOOTPRINT = {"schema": 1, "groups": GROUPS, "record": RECORD}

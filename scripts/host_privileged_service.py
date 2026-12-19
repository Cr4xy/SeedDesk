"""Account client for the independent host package process."""
from root_package_client import call

def files(*args, **kwargs):
    return call('host_privileged_service', 'files', *args, **kwargs)

def census_identity(*args, **kwargs):
    return call('host_privileged_service', 'census_identity', *args, **kwargs)

def census_binary(*args, **kwargs):
    return call('host_privileged_service', 'census_binary', *args, **kwargs)

def guest_census_binary(*args, **kwargs):
    return call('host_privileged_service', 'guest_census_binary', *args, **kwargs)

def census_package_bytes(*args, **kwargs):
    return call('host_privileged_service', 'census_package_bytes', *args, **kwargs)

from pathlib import Path
from root_package_client import Account
HELPER = 'usr/lib/seeddesk/privileged-service.py'
CENSUS_LIBRARY = 'usr/lib/seeddesk/privileged-census.so'
UNIT_PATH = 'usr/lib/systemd/system/seeddesk-privileged.service'
SOCKET_UNIT_PATH = 'usr/lib/systemd/system/seeddesk-privileged.socket'
MODULE_DIRECTORY = 'usr/lib/seeddesk/privileged_service'

_payload = dict(files(Path(__file__).resolve().parents[1], Account("fixture", 1)))
UNIT = _payload[UNIT_PATH]
SOCKET_UNIT = _payload[SOCKET_UNIT_PATH]
SOCKET_PATH = "/run/seeddesk-privileged/control"
LOGIN_RECORD = "/run/seeddesk/login-session"
LEAF = "/seeddesk-background-work.service/work"

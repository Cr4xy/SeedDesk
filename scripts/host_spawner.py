"""Account client for the independent host package process."""
from root_package_client import call
DIRECTORY = "usr/lib/seeddesk/spawner"
EXECUTABLE = DIRECTORY + "/seeddesk-spawner"
# The display-manager preparer's socket; every login runs the installed
# executable afresh, so no long-running service of this package exists.
SOCKET = "seeddesk-login-preparer.socket"

def identity(*args, **kwargs):
    return call('host_spawner', 'identity', *args, **kwargs)

def binary(*args, **kwargs):
    return call('host_spawner', 'binary', *args, **kwargs)

def guest_binary(*args, **kwargs):
    return call('host_spawner', 'guest_binary', *args, **kwargs)

def package_bytes(*args, **kwargs):
    return call('host_spawner', 'package_bytes', *args, **kwargs)

def files(*args, **kwargs):
    return call('host_spawner', 'files', *args, **kwargs)

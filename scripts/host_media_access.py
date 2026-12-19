"""Account client for the independent host package process."""
from root_package_client import call

def files(*args, **kwargs):
    return call('host_media_access', 'files', *args, **kwargs)

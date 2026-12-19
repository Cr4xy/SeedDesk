"""Account client for the independent host package process."""
from root_package_client import call

def version(*args, **kwargs):
    return call('root_helper_build', 'version', *args, **kwargs)

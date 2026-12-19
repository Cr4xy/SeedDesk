"""Account-side values for the independent host package process."""
from root_package_client import Account, call
def files(*args, **kwargs):
    return call("host_power_access", "files", *args, **kwargs)

"""Exact native command admission for controlled test transport endpoints: decodes privileged guest
requests without ever executing sudo on the host (real child contracts run the unchanged batch as
the current user).
"""
import json
import shlex

from vm_acceptance.native_processes import NATIVE_PROCESS_BATCH


def native_request(command):
    parts = shlex.split(command)
    if NATIVE_PROCESS_BATCH not in parts:
        return None
    try:
        request = json.loads(parts[-1])
    except (IndexError, ValueError) as error:
        raise AssertionError("native fixture request has no complete JSON payload") from error
    if type(request) is not dict or type(request.get("terminate")) is not bool:
        raise AssertionError("native fixture termination must be an explicit boolean")
    prefix = ["sudo", "-n"] if request["terminate"] else []
    expected = prefix + ["python3", "-c", NATIVE_PROCESS_BATCH]
    if parts[:-1] != expected:
        raise AssertionError("native fixture privilege does not match its termination request")
    return request

"""Fixed dedicated-core recover operation."""
from ...core import Operation
from ..dedicated_cores.engine import recover

OPERATION = Operation(33, recover, start=True, mutation=True)

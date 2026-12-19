"""Fixed dedicated-core return_group operation."""
from ...core import Operation
from ..dedicated_cores.engine import return_group

OPERATION = Operation(32, return_group, start=True, mutation=True)

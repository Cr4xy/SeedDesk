#!/usr/bin/python3
"""Package-owned entry for the independent cgroup/network component."""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from privileged_service.network.server import serve

if __name__ == "__main__":
    serve()

#!/usr/bin/python3
"""Entry installed directly under /usr/lib/seeddesk."""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from privileged_service.server import serve

if __name__ == "__main__":
    serve()

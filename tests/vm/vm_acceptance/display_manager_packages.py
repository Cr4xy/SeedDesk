"""Serves DM packages to the unchanged sealed guest via QEMU user-net loopback (10.0.2.2), exposing
only the recipe's pinned resources through the authenticated provisioning store.
"""
from __future__ import annotations

from contextlib import contextmanager
import socketserver
import threading

from .guest_recipes import selected_guest_recipe


@contextmanager
def case_packages(guest, *, deadline):
    recipe = selected_guest_recipe()
    with recipe.display_manager_package_store(guest.work / "display-manager-packages.log") as (connection, command):
        class Handler(socketserver.StreamRequestHandler):
            def handle(self):
                self.request.settimeout(deadline.remaining)
                connection().serve(self.rfile, self.wfile.write)

        with socketserver.ThreadingTCPServer(("127.0.0.1", 0), Handler) as server:
            worker = threading.Thread(target=server.serve_forever, name="display-manager-package-store")
            worker.start()
            try:
                yield command(server.server_address[1])
            finally:
                server.shutdown()
                worker.join()

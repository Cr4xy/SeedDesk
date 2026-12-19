"""scripts/unix_socket_address.py: sockets below a folder longer than a socket address holds."""

from __future__ import annotations

import errno
import os
from pathlib import Path
import socket
import stat
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import unix_socket_address  # noqa: E402


class UnixSocketAddressTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.folder = Path(temporary.name) / ("a" * 60) / ("b" * 60)
        self.folder.mkdir(parents=True)

    def test_a_socket_below_a_long_folder_is_bound_and_reached_at_its_full_path(self):
        path = self.folder / "socket"
        self.assertGreater(len(os.fsencode(path)), 108)
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as direct:
            with self.assertRaises(OSError):
                direct.bind(os.fspath(path))
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
            unix_socket_address.bind(listener, path)
            listener.listen(1)
            self.assertTrue(stat.S_ISSOCK(os.lstat(path).st_mode), "the socket is not at its full path")
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
                unix_socket_address.connect(client, path)
                accepted, _ = listener.accept()
                with accepted:
                    client.sendall(b"ping")
                    self.assertEqual(accepted.recv(4), b"ping")

    def test_a_short_path_is_its_own_address_and_a_long_name_is_refused(self):
        short = "/tmp/s"
        with unix_socket_address.address(short) as reached:
            self.assertEqual(reached, short)
        with self.assertRaises(OSError) as refused:
            with unix_socket_address.address(self.folder / ("n" * 100)):
                pass
        self.assertEqual(refused.exception.errno, errno.ENAMETOOLONG)
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
            with self.assertRaises(FileNotFoundError):
                unix_socket_address.connect(client, self.folder / "absent")


if __name__ == "__main__":
    unittest.main()

"""Search for the protected launch record before initial publication."""
import os
from pathlib import Path
import stat

MODE = "/var/lib/seeddesk/broker-launch-mode-v1"


def exists(absolute, *, root=Path("/"), owner=0):
    """Search protected descriptors; a leaf of any type counts as present."""
    path = Path(absolute)
    if not path.is_absolute() or ".." in path.parts:
        raise ValueError("fresh-host checks require fixed absolute paths")
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC
    directory = os.open(root, flags)
    try:
        for name in path.parts[1:-1]:
            metadata = os.fstat(directory)
            if metadata.st_uid != owner or metadata.st_mode & 0o022:
                raise ValueError("fresh-host ancestry is not protected")
            try:
                child = os.open(name, flags, dir_fd=directory)
            except FileNotFoundError:
                return False
            os.close(directory)
            directory = child
        metadata = os.fstat(directory)
        if metadata.st_uid != owner or metadata.st_mode & 0o022:
            raise ValueError("fresh-host ancestry is not protected")
        try:
            os.stat(path.name, dir_fd=directory, follow_symlinks=False)
            return True
        except FileNotFoundError:
            return False
    finally:
        os.close(directory)


"""Fixed root publication, with descriptor ancestry and explicit modes."""
import os
from pathlib import Path
import stat


def directory(path, mode=0o755, *, owner=0, anchor=Path("/"), create=True, missing_ok=False):
    path = Path(path)
    anchor = Path(anchor)
    if not path.is_absolute() or ".." in path.parts or not path.is_relative_to(anchor):
        raise ValueError("root publication needs a fixed absolute directory")
    descriptor = os.open(anchor, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        metadata = os.fstat(descriptor)
        if metadata.st_uid != owner or metadata.st_mode & 0o022:
            raise ValueError("root publication anchor is not protected")
        for component in path.relative_to(anchor).parts:
            try:
                child = os.open(component, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC,
                                dir_fd=descriptor)
            except FileNotFoundError:
                if not create:
                    if missing_ok:
                        return descriptor  # All existing ancestry was verified.
                    raise
                os.mkdir(component, mode, dir_fd=descriptor)
                child = os.open(component, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC,
                                dir_fd=descriptor)
                os.fchmod(child, mode)
                if owner == 0:
                    os.fchown(child, 0, 0)
                os.fsync(descriptor)
            metadata = os.fstat(child)
            if (not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != owner or metadata.st_mode & 0o022):
                os.close(child)
                raise ValueError("root publication ancestry is not protected")
            os.close(descriptor)
            descriptor = child
        return descriptor
    except BaseException:
        os.close(descriptor)
        raise


def write_at(parent, name, data, mode=0o600, *, owner=0):
    temporary = "." + name + "." + os.urandom(16).hex()
    created = False
    try:
        descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC,
                             0o600, dir_fd=parent)
        created = True
        with os.fdopen(descriptor, "wb") as output:  # atomic-write: exempt unpublished create-new inode
            os.fchmod(output.fileno(), 0o600)
            if owner == 0:
                os.fchown(output.fileno(), 0, 0)
            output.write(data)
            output.flush()
            os.fchmod(output.fileno(), mode)
            os.fsync(output.fileno())
        os.rename(temporary, name, src_dir_fd=parent, dst_dir_fd=parent)
        created = False
        os.fsync(parent)
    finally:
        if created:
            try:
                os.unlink(temporary, dir_fd=parent)
            except FileNotFoundError:
                pass


def write(path, data, mode=0o600, *, owner=0, anchor=Path("/")):
    path = Path(path)
    parent = directory(path.parent, owner=owner, anchor=anchor)
    try:
        write_at(parent, path.name, data, mode, owner=owner)
    finally:
        os.close(parent)


def publish_executable(source, destination):
    # source is root-created verified staging, never an account path.
    descriptor = os.open(source, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
    with os.fdopen(descriptor, "rb") as input:
        metadata = os.fstat(input.fileno())
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_nlink != 1
                or metadata.st_mode & 0o022 or not 4 <= metadata.st_size <= 128 * 1024 * 1024):
            raise ValueError("invalid root executable staging")
        data = input.read(128 * 1024 * 1024 + 1)
    if len(data) != metadata.st_size or not data.startswith(b"\x7fELF"):
        raise ValueError("incomplete root executable staging")
    parent = directory(Path(destination).parent, mode=0o711)
    os.close(parent)
    write(destination, data, 0o555)


def remove(path, *, owner=0, anchor=Path("/")):
    path = Path(path)
    parent = directory(path.parent, owner=owner, anchor=anchor)
    try:
        try:
            os.unlink(path.name, dir_fd=parent)
        except FileNotFoundError:
            pass
        os.fsync(parent)
    finally:
        os.close(parent)

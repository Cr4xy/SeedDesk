"""Lossless evidence storage. Callers own producer/reader and reference locks.

The original pathname is the stable evidence identity. read_evidence accepts
that name before and after archival. No API deletes diagnostic content.
"""
from contextlib import contextmanager, nullcontext
import argparse
import gzip
import hashlib
import os
from pathlib import Path
import sys
import re
import secrets

from diagnostic_lifetime import Keep, directory_fd, owned, read_json, signature

CHUNK = 1024 * 1024


def durable_json(path, value):
    """Publish immutable recovery evidence without replacing an existing name."""
    from diagnostic_lifetime import write_new
    write_new(path, value, durable=True)


def compare(raw, compressed):
    checksum = hashlib.sha256()
    size = 0
    raw.seek(0)
    with gzip.GzipFile(fileobj=compressed, mode='rb') as decoded:
        while True:
            left, right = raw.read(CHUNK), decoded.read(CHUNK)
            if left != right:
                raise Keep('archive round trip differs from original evidence')
            if not left:
                break
            checksum.update(left)
            size += len(left)
    return size, checksum.hexdigest()


def archive_locked(path, fd, validate=lambda: None, publication=nullcontext):
    """
    Caller holds the raw inode exclusively throughout publication; durable intent binds temp/final
    names to it.
    Recovery repeats byte verification (never inferring success from a missing original); validate
    rechecks caller refs/holds before retirement.
    """
    path = Path(path)
    before = owned(path)
    if signature(before) != signature(os.fstat(fd)):
        raise Keep('evidence pathname changed')
    compressed = path.with_name(path.name + '.gz')
    pending = path.with_name(path.name + '.gz.pending')
    receipt = path.with_name(path.name + '.archive.json')
    intent = path.with_name(path.name + '.archive-intent.json')
    expected = dict(schema=1, contract='lossless_evidence_v1', source=path.name,
                    source_identity=signature(before))
    if any(path.parent.glob(path.name + '.hold-*')):
        raise Keep('durable evidence hold remains')
    validate()
    if intent.exists():
        if read_json(intent) != expected:
            raise Keep('archive intent belongs to different evidence')
    else:
        if any(os.path.lexists(p) for p in (compressed, pending, receipt)):
            raise Keep('archive publication has unknown ownership')
        durable_json(intent, expected)
    with directory_fd(path.parent) as parent:
        # An interrupted partial encoding is rebuildable only because the
        # durable intent still describes the complete, unchanged raw source.
        if os.path.lexists(pending):
            owned(pending, single_link=False)
            if pending.stat().st_nlink != 1 and (not compressed.exists() or
                    signature(pending.stat())[:2] != signature(compressed.stat())[:2]):
                raise Keep('temporary archive has unknown hard links')
            pending.unlink()
        if not os.path.lexists(compressed):
            out_fd = os.open(pending.name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC,
                             0o600, dir_fd=parent)
            with os.fdopen(out_fd, 'wb') as output, os.fdopen(os.dup(fd), 'rb') as source:
                source.seek(0)
                with gzip.GzipFile(fileobj=output, mode='wb', filename='', mtime=0, compresslevel=6) as encoder:
                    while block := source.read(CHUNK):
                        encoder.write(block)
                output.flush()
                os.fsync(output.fileno())
            # link is exclusive publication; never overwrite existing evidence.
            os.link(pending.name, compressed.name, src_dir_fd=parent, dst_dir_fd=parent, follow_symlinks=False)
            pending.unlink()
            os.fsync(parent)
        owned(compressed)
        archive_fd = os.open(compressed.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=parent)
        with os.fdopen(archive_fd, 'rb') as encoded, os.fdopen(os.dup(fd), 'rb') as source:
            size, checksum = compare(source, encoded)
            archive_identity = signature(os.fstat(encoded.fileno()))
        manifest = dict(**expected, bytes=size, sha256=checksum, archive=compressed.name,
                        archive_identity=archive_identity)
        if receipt.exists():
            if read_json(receipt) != manifest:
                raise Keep('archive receipt changed')
        else:
            durable_json(receipt, manifest)
        # Compression does not hold up transcript/reference publication. Only
        # the final recheck and raw retirement share its publication lock.
        with publication():
            if signature(owned(path)) != expected['source_identity'] or signature(os.fstat(fd)) != expected['source_identity']:
                raise Keep('original changed during archival')
            if signature(owned(compressed)) != archive_identity:
                raise Keep('archive changed before retirement')
            validate()
            if any(path.parent.glob(path.name + '.hold-*')):
                raise Keep('durable evidence hold remains')
            if signature(os.fstat(parent))[:2] != signature(owned(path.parent, directory=True))[:2]:
                raise Keep('evidence directory changed before retirement')
            # Include the durable metadata in net allocation, never logical sizes.
            cost = sum(owned(p).st_blocks * 512 for p in (compressed, receipt, intent))
            saved = before.st_blocks * 512 - cost
            if saved <= 0:
                # Keep the complete raw copy; remove only this verified encoding.
                compressed.unlink()
                receipt.unlink()
                intent.unlink()
                os.fsync(parent)
                return dict(archived=False, saved_allocated_bytes=0, logical_bytes=size)
            os.unlink(path.name, dir_fd=parent)
            os.fsync(parent)
            # The receipt contains the recovery identity after retirement.
            intent.unlink()
            os.fsync(parent)
            return dict(archived=True, saved_allocated_bytes=before.st_blocks * 512 -
                        sum(owned(p).st_blocks * 512 for p in (compressed, receipt)), logical_bytes=size)



@contextmanager
def read_evidence(path):
    """Read exact bytes, using the existing inode reader lock on either form."""
    from diagnostic_lifetime import trace_lock
    from lock_context import LockPurpose
    path = Path(path)
    # Only acquisition may choose a fallback; a FileNotFoundError raised by
    # the consumer must propagate, never cause a second contextmanager yield.
    from contextlib import ExitStack
    with ExitStack() as stack:
        try:
            fd, _, _ = stack.enter_context(trace_lock(path, LockPurpose.DIAGNOSTIC_TRACE_READ, shared=True))
            compressed = False
        except FileNotFoundError:
            fd, _, _ = stack.enter_context(trace_lock(path.with_name(path.name + '.gz'),
                LockPurpose.DIAGNOSTIC_TRACE_READ, shared=True))
            compressed = True
        stream = stack.enter_context(os.fdopen(os.dup(fd), 'rb'))
        if compressed:
            manifest = read_json(path.with_name(path.name + '.archive.json'))
            if manifest.get('contract') != 'lossless_evidence_v1' or manifest.get('archive_identity') != signature(os.fstat(fd)):
                raise Keep('archive identity disagrees with its receipt')
            yield stack.enter_context(gzip.GzipFile(fileobj=stream, mode='rb'))
        else:
            yield stream


def hold_evidence(path, token=None):
    """
    Durable explicit hold surviving every chat/provider/UI lifecycle; only an explicit matching
    token releases it.
    Preserves raw bytes if placed before archival and protects the immutable archive afterwards.
    """
    from diagnostic_lifetime import trace_lock
    from lock_context import LockPurpose
    path = Path(path)
    candidate = path if path.exists() else path.with_name(path.name + '.gz')
    with trace_lock(candidate, LockPurpose.DIAGNOSTIC_TRACE_PIN) as (fd, parent, _):
        identity = signature(os.fstat(fd))[:2]
        if token is None:
            token = secrets.token_hex(16)
            durable_json(path.with_name(path.name + '.hold-' + token),
                         dict(schema=1, source=path.name, held_inode=identity))
            return token
        if not re.fullmatch('[0-9a-f]{32}', token):
            raise Keep('invalid evidence hold token')
        held = path.with_name(path.name + '.hold-' + token)
        value = read_json(held)
        if value != dict(schema=1, source=path.name, held_inode=identity):
            raise Keep('hold identity changed; preserve for investigation')
        os.unlink(held.name, dir_fd=parent)
        os.fsync(parent)
        return token


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('operation', choices=('read', 'search', 'hold', 'release'))
    parser.add_argument('path', type=Path)
    parser.add_argument('text', nargs='?')
    args = parser.parse_args()
    if args.operation in {'hold', 'release'}:
        if args.operation == 'release' and args.text is None:
            parser.error('release requires the exact hold token')
        print(hold_evidence(args.path, args.text if args.operation == 'release' else None))
        return 0
    with read_evidence(args.path) as source:
        if args.operation == 'read':
            while data := source.read(CHUNK):
                sys.stdout.buffer.write(data)
        else:
            if args.text is None:
                parser.error('search requires literal text')
            needle = args.text.encode()
            number, tail = 1, b''
            while fragment := source.readline(CHUNK):
                data = tail + fragment
                if needle in data:
                    sys.stdout.buffer.write(str(number).encode() + b':' + data)
                number += fragment.count(b'\n')
                tail = b'' if fragment.endswith(b'\n') else data[-max(0, len(needle) - 1):] if len(needle) > 1 else b''
    return 0


if __name__ == '__main__':
    raise SystemExit(main())

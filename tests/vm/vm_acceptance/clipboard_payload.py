from __future__ import annotations

import base64
import contextvars
import json
import shlex
import threading

from .causal_wait import await_condition
from .keyboard import walk_switcher_to
from .operation import current_deadline
from .pointer import latest_wayland_socket


X11_PNG_READ = r'''
import base64, subprocess, sys
# No shell pipeline: a timed-out or refused selection must not become a
# successful byte count. EOF and xclip's successful exit are both required.
read = subprocess.run(['xclip', '-selection', 'clipboard', '-t', 'image/png', '-o'],
                      stdout=subprocess.PIPE, check=True, timeout=float(sys.argv[1]))
print(base64.b64encode(read.stdout).decode('ascii'))
'''


def checked_png_read(read, *, wayland=False) -> bytes:
    if read.returncode != 0:
        raise RuntimeError(f"clipboard PNG read failed ({read.returncode}): {read.stderr.strip()}")
    encoded = read.stdout.strip()
    if wayland:
        report = json.loads(encoded)
        if report.get('mime_type') != 'image/png' or report.get('truncated') is not False:
            raise RuntimeError('clipboard PNG read was incomplete or had the wrong MIME type')
        encoded = report['data_base64']
    try:
        payload = base64.b64decode(encoded, validate=True)
    except (ValueError, TypeError) as error:
        raise RuntimeError('clipboard PNG read returned invalid payload encoding') from error
    if not payload.startswith(b'\x89PNG\r\n\x1a\n'):
        raise RuntimeError('clipboard PNG read returned no complete PNG signature')
    return payload


def x11_clipboard_png(guest, display: str) -> bytes:
    deadline = current_deadline()
    deadline.check('starting a complete X11 clipboard read')
    read = guest.ssh(f"env DISPLAY={shlex.quote(display)} python3 -c "
        + shlex.quote(X11_PNG_READ) + ' ' + shlex.quote(str(deadline.remaining)), check=False)
    deadline.check('accepting a complete X11 clipboard read')
    return checked_png_read(read)


def wayland_clipboard_png(guest, expected_bytes: int) -> bytes:
    """Read the broker's Wayland selection independently of Xwayland, owning the SSH call to
    completion and focusing its temporary window via ordinary input; `expected_bytes` acts as a
    strict ceiling so incomplete offers never become the reference payload.
    """
    deadline = current_deadline()
    deadline.check('starting an independent Wayland clipboard read')
    socket = latest_wayland_socket(guest)
    before = guest.observe_desktop()['windows']
    identities = {item['id'] for item in before}
    focused = next((item['id'] for item in before if item.get('focused')), None)
    command = ('env XDG_RUNTIME_DIR=' + shlex.quote(str(socket.parent))
        + ' WAYLAND_DISPLAY=' + shlex.quote(socket.name)
        + ' /opt/seeddesk/seeddesk-wayland-probe --clipboard-read'
          ' --mime-type image/png --max-bytes ' + shlex.quote(str(expected_bytes)))
    answer = {}
    done = threading.Event()
    context = contextvars.copy_context()

    def read_offer():
        try:
            answer['read'] = guest.ssh(command, check=False)
        except Exception as error:
            answer['error'] = error
        finally:
            done.set()

    def reader_windows():
        if 'error' in answer:
            raise answer['error']
        # This fixture starts exactly one window. Canonical observations carry
        # immutable identities and geometry, but deliberately omit titles.
        windows = [item for item in guest.observe_desktop()['windows']
                   if item['id'] not in identities and item.get('mapped')]
        if len(windows) > 1:
            raise RuntimeError('the clipboard reader window was ambiguous')
        return windows

    worker = threading.Thread(target=lambda: context.run(read_offer))
    worker.start()
    try:
        await_condition(lambda: done.is_set() or bool(reader_windows()), bool,
            boundary='clipboard reader mapped or completed', seconds=deadline.remaining)
        if not done.is_set() and not walk_switcher_to(guest,
                lambda: done.is_set() or any(item.get('focused') for item in reader_windows()),
                seconds=deadline.remaining):
            raise RuntimeError('the clipboard reader never received the keyboard')
    finally:
        # The SSH transport and probe have their existing hang guards. Joining
        # also on a focus failure keeps this fixture's process owned to its end.
        worker.join()
    if 'error' in answer:
        raise answer['error']
    payload = checked_png_read(answer['read'], wayland=True)
    if focused is not None:
        await_condition(guest.observe_desktop,
            lambda state: any(item['id'] == focused and item.get('focused')
                              for item in state['windows']),
            boundary='clipboard reader returned the prior keyboard focus',
            seconds=deadline.remaining)
    deadline.check('accepting a complete Wayland clipboard read')
    return payload

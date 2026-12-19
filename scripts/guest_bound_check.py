"""No guest-side test code ends a wait by a written number of seconds: a `make tree-check` rule.

The VM harness (`tests/vm/vm_acceptance/`) waits for
guests, for the processes they start and for the programs they ship into a guest as source text. A written number
of seconds there is a verdict the machine's load can reach: a guest starved on a busy host answers later than any
number written for a quiet one, and a correct product then fails. The login's guest helpers gave `loginctl` a
written 20 seconds, and forty of the harness's own bounded waits gave an outcome `ACTION_OUTCOME_TIMEOUT` or another
written number while guests stalled 12-18 s on a loaded host. `make tree-check`, which runs first in every gate, the
Flake Gate and the flake hunt, runs this check (`scripts/test_jobs.py check`); `tests/vm/test_guest_bound_check.py`
tests it and holds the repository to it. There is no list of allowed sites and no exemption marker.

What it refuses
===============

In every Python file of those two directories, and of the programs beside the harness that `SCOPES` names (the
Codex double, the public portal client, the touchpad service, the Camera client and the logind and UPower oracle
the guest runs, `tests/vm/fake_codex.py`, `portal_client.py`, `interactive_input.py`, `camera_guest_fixture.py` and
`power_service_fixture.py`, and the unit tests' host fixtures `audio_fixture_custody.py` and
`snapshot_qemu_fixture.py`), and in every program a string constant there holds that reads as Python with a call in
it (docstrings apart; three levels of strings in strings deep), a wait limit written in the source:

* the `timeout` keyword of any call (`subprocess.run`, `Popen.wait`, `communicate`, `queue.get`, `urlopen`, a
  harness helper), unless its running out decides nothing in place (below);
* `settimeout(N)`, `setdefaulttimeout(N)` and `create_connection`'s limit, by position or keyword, wherever they
  stand: a socket keeps its limit for every later wait on it, which the rule does not follow;
* a parameter named `timeout` with a written default: every caller that names no bound of its own waits that
  number (`timeout=None`, then what is left of the operation, is the derived default). Not when every use of the
  parameter is a limit whose running out decides nothing (below), as a cleanup helper's own grace is;
* `.wait(N)`, `.poll(N)` and `.join(N)` when running out is made a failure where the call stands: in an `assert`
  or the condition of a `require(...)`, or in the test of an `if`/`while` whose branch taken on expiry fails;
* the budget of a `margins.bounded_wait(kind, budget)` frame, by position or keyword, whose running out may fail
  (below), unless its kind is a settle window (`SETTLE_KINDS`, the ledger's `JOURNAL_QUIET` and `FRAME_QUIET`):
  there running out undisturbed is the pass, and the window keeps its written length. A kind the source does not
  name (`bounded_wait(kind, ...)`) is read as a deadline;
* the budget of a journal or guest-path wait declared to branch (`wait_for_journal`, `Guest.wait_for_journal` or
  `wait_for_guest_path` with `branches=` anything but `False`; `seconds=`, or the fourth argument of the function,
  also called through its module, and the second of the method, told apart by how many positional arguments the
  call has) whose running out may fail, or whose miss an `if` on it returns to a caller. Such a wait keeps its written seconds where these
  helpers otherwise make them generous, so the declaration is read rather than trusted: the call is judged as a
  frame is (below), standing for the frame;
* a lifetime written from a monotonic clock read, `name = time.monotonic() + N` (`monotonic` or `perf_counter`,
  either order), whose running out fails or is handed on to a caller, as a frame's is (below). A loop it ends
  (`name` read by the loop's own test, or by an `if` whose branch leaves the loop) is read as a frame is: its body
  or `else` failing in place or returning a value judges it, and so does a statement after it, before the end of its
  function, that fails in place. A loop that also ends on what it waits for (more than the lifetime in its test, a
  test that does not read it, a `for` loop's items, another `break`) is a wait for that, and a value returned after
  it hands the verdict on too. An `if` on `name` with a branch that fails in place or returns a value judges it
  where it stands. A wait whose arguments read `name` (a returning wait, a socket's limit, `select`, any call given
  a `timeout`) judges it when the wait is returned, fails where it stands, or is followed by a statement that fails
  in place or returns a value, when its own handler for an expiry fails in place (`raise ... from error`, a bare
  `raise`, `require(False, ...)`; a generic handler after one that names an expiry is not its own, as Python hands
  the expiry to the first), and when it raises its expiry with no expiry handler and no `suppress` of one around it
  in its function (`subprocess.run(..., timeout=end - time.monotonic())` alone; a handler for other errors only is
  none), since its expiry then goes to the caller as an exception; it decides nothing in place only when it reports
  its expiry by raising (not `poll`, `join` or `select`, which report it by returning, nor `wait` unless the handler
  names `TimeoutExpired`, which `Popen.wait` raises) in a `try` whose every handler for an expiry neither fails nor
  keeps the error it caught (assigns, returns or stores it; logging it keeps nothing), or under a
  `contextlib.suppress` of one, and even then a statement after that `try` or `with` that fails in place judges the
  expiry the handler recorded (`out = None` or a flag, then a check), as what follows a frame does; a `wait`
  answered so is still judged where it stands, since an `Event.wait` returns its expiry there. Inside the frame's
  own poll, a use of the lifetime is the frame's pace: running out goes round under the frame's budget, a loop's
  body returning is the frame's, and the reading stops at the poll's end. That holds only when the poll's test is
  the frame's expiry alone (`while not wait.expired:`, the frame bound by `as wait`), the frame bounds a wait for an
  event (not a settle window, whose budget is written and unread), and nothing in the poll's body but the use's own
  statement returns, breaks out of the poll or fails, before the use or after it: the body runs again on the next
  round. Anywhere else in a frame (a count or item loop, a poll with more in its test or left otherwise, a settle
  window's poll) it is read as ever. These conditions hold for a lifetime's loop and its other uses; an answered
  raising wait inside any frame's poll is that poll's pace whatever else the poll does, as canon reads every
  answered wait (a raising wait has no loop of its own, so its success is checked outside it). A pace (`if
  time.monotonic() >= due:` that clicks again) or a collection window that only the lifetime ends (`while
  time.monotonic() < ends: look()`) keeps its number, whatever its function returns afterwards: that is what the run
  saw, not the lifetime's verdict.

Failing in place is a `raise`, an `assert`, or a call of `require` (the VM harness's failure, `core.require`),
`fail`, `exit` or `_exit`; an exit with no status or status 0 ends quietly and is no failure.

A limit no source writes has the same effect: dbus-python ends a D-Bus call it tracks, blocking or with reply
handlers, after libdbus's 25 seconds when the call names no limit, and GDBus a call given -1 after its own 25. In
every program the rule reads, and the text it ships, it refuses the entry points that never name a limit
(`_default_limit`): dbus-python's bus connections, which say Hello (`BusConnection`, `SessionBus`, `SystemBus`,
`StarterBus`, `dbus.Bus`); its bus helpers, which ask the bus daemon (`get_name_owner`, `name_has_owner` and the
others of `_BUS_HELPERS`), called on a bus connection: one made in the call, a name or attribute the program binds
to one, or one whose own name says it is a bus (`bus`, `self.bus`, `system_bus`); in a program that makes such a
bus connection, a proxy of a well-known name (`get_object`) and a receiver of a well-known sender
(`add_signal_receiver`), each of which asks the name's owner (the name written there, or a module-level name bound
once to it; a plain `dbus.connection.Connection` asks nothing for either); `call_blocking`, `call_async`,
`send_message_with_reply` and `send_message_with_reply_and_block` naming no timeout; GDBus's `call_sync` given -1, a
connection's (the eighth argument) or a proxy's (the fourth), or as `timeout_msec`; and a GDBus connection of the
program's own that GDBus registers by its own Hello (`new_for_address_sync`, `new_for_address`,
`DBusConnection.new_sync`, with `MESSAGE_BUS_CONNECTION` written in its flags or under a name the program binds to
them). Name the limit (what is left of the operation, the stage's seconds), send the call untracked
(`PublicPortal.call`), call through GDBus with `GLib.MAXINT`, its documented no-timeout, and register an own
connection by a Hello of the program's own
(`AUTHENTICATION_CLIENT` alone, then `Hello`, as `guest_bus.registered_connection` does).

GDBus treats a connection it did not register as a peer's. Its `get_unique_name()` answers None (Hello's answer is
the name); a signal subscription on it sends the bus no AddMatch, so no broadcast signal arrives; and one that
names a sender is dropped (`signal_subscribe` returns 0, with only a warning on stderr). Calls, `register_object`,
calls that come in by a well-known name, RequestName and emitting a signal work as on a registered connection. So
in a program that opens such a connection (an own GDBus connection without `MESSAGE_BUS_CONNECTION`, or
`registered_connection`), every `signal_subscribe` is refused (`SUBSCRIPTION_RULE`): a wait for the signal would
run to its bound, and a check for its absence would pass. Add the match by AddMatch and follow the sender's owner,
as `PublicPortal.receive` does.

dbus-python's plain connection (`dbus.connection.Connection`, also under a name the program imports for its class
or its module) has the same trap: its `add_signal_receiver` matches only in the program, sending the bus no
AddMatch and comparing a well-known sender as written until `set_sender_name_owner` names its owner
(`BusConnection`'s override does both, under libdbus's default). So in a program that makes one, a receiver is
refused (`SUBSCRIPTION_RULE`) unless its function keeps it under a name,
sends its rule by a call that names "AddMatch" and is given `str(<name>)`, and, for a well-known sender written
there, sets that sender's owner on it, as the Camera client's and `PublicPortal.receive` do.

A `bounded_wait` frame does not fail by itself: its body polls `.expired`, and what follows judges. Its running out
is taken to fail when its body fails in place or returns a value (the caller judges what the wait saw), or when a
statement that runs after it fails in place: the rest of its block, then the rest of the block around each
statement that holds it, up to the end of its function, stopping at the first statement that opens another
bounded wait, whose judgement what follows is. Otherwise it decides nothing and keeps its number: the grace before
an escalation (`kill -KILL` after five seconds, the next corner after a look at the first), a calibration loop. A
frame that is not a `with` item of its own is read as failing.

A branching journal or guest-path wait is taken to fail when its answer is made a failure where the call stands
(an `assert`, the condition of a `require`, the test of an `if`/`while` whose expiry branch fails), when it is
returned or stands in a function of its own (a lambda: the caller judges), or when a statement that runs after
the call's own statement fails in place, followed as for a frame and stopping at the first statement that opens
another wait, a frame or one of these helpers. A branching wait in a loop of a `bounded_wait` frame is that
frame's pace (a retried Enter): running out goes round the loop again under the frame's budget, and what follows
the loop is the frame's judgement, read for the frame's own budget. Otherwise it keeps its number: a probe whose
miss moves a pointer walk on to the next device, a look whose miss the answer of a later wait judges.

A `timeout` keyword decides nothing in place, and is not read, when its call stands in the body of a `try` whose
handler for an expiry (`TimeoutExpired`, `TimeoutError`, `timeout`, `queue.Empty`, `URLError`, `Exception`,
`BaseException` or a bare `except`) does not itself fail: it escalates (kills, terminates or signals what it
waited for), loops again, returns "unavailable" or does nothing, as a cleanup ladder or the window after a stack
request does; or in the body of a `with contextlib.suppress(...)` of such an expiry. Nor when the call, or its
negation, is the whole test of an `if`/`while` whose expiry branch does not fail (a pace: `while not
halt.wait(1.0)`), or stands in an `except` handler or a `finally` block.

A limit is written when it is a number, a module-level name bound once to a number, an upper-case name the module
does not bind to anything else (a constant, wherever it was bound: `ACTION_OUTCOME_TIMEOUT` is imported, and its
name stands for its number, as in `hang_guard_check`), arithmetic of those, a conditional or `or` with such a
branch (`remaining if deadline else 180`), or `min(...)` with such an argument (a fixed cap). An upper-case name
the module binds at its top level to something that is not a number (`BUDGET = dilated(30)`) is derived; one bound
only inside a function or class, or under a module-level `if` or `try`, is read as written, as an imported one is.
Zero and -1 are no limits: a look that does not wait, and no limit at all. A written margin added to a derived value (`arguments.seconds +
600`) is not written: the sum is derived.

The text that builds a guest image is not read: the `-> str` functions the image's cache key reaches
(`parents_mode_check.image_functions`). It runs while the image is built, the same in every run, and changing it
rebuilds every machine's provisioned image. What the key reaches that is not text (the host expanding a pinned
package index for the plan) is the host's own wait and is read. So is a file whose whole bytes the key digests (the
boot discovery programs `fedora_packages/boot.py` and `arch_packages/boot.py`): a repair there rebuilds every
machine's image too. Neither holds a written limit.

What to write instead
=====================

Best, the event itself with no limit, where something else bounds the wait: a program shipped into the guest
waits for its commands without one when the host's guest command bounds it (`operation_scope` around `guest.ssh`).
Otherwise, in this order:

* inside an operation, what is left of it: `deadline.remaining`, or `event_seconds(N, boundary)` (also as a
  `bounded_wait` budget);
* in the stage tool's guest work, the stage's own unit `seconds`, which the host derives from the guest's measured
  boot (`max(300, boot * 40)`: a written factor and floor) and passes in. That is only a longer, boot-scaled hang
  guard, nothing more;
* only where no operation is open and no event ends the wait, the stall budget `host_pressure.dilated(N)`: a
  written number made generous, not a measurement, whose failure says that a stall was met
  (`host_pressure.timeout_report`). The rule cannot check that text; review does.

A limit whose running out decides nothing (a cleanup or escalation ladder, the window after SIGUSR1, a pace,
failure evidence) keeps its written number. Nearby forms belong to other rules: `hang_guard_check` (a written
first argument of `bounded_seconds` in the VM layer, an asyncio wait's bound in the tests), `wall_deadline_check`
(a loop that fails on the real clock), `guest_wait_bound_check` (a bound in text typed into a guest terminal),
`login_bound_check` (the product's login).

What it cannot see
==================

* A limit handed on under another name or position: a harness helper's budget (`wait_until(..., seconds=N)`,
  `submit_terminal_command(..., seconds=15.0)`, `settle_frame(..., deadline_seconds=...)`, a `bounded_wait` budget
  handed in as a parameter), a stage unit written at its call (`run(output, 420, ...)`), a written
  default of a parameter with another name (`seconds: float = 15.0`), a field of data or a request
  (`deadline_seconds=min(2.0, ...)`, a request's `'seconds'`, `observe_timeout_ms`): whether the receiver waits
  with it cannot be told from the call without a list of names. The journal and guest-path waits
  (`wait_for_journal`, `wait_for_guest_path`) make the written budget they are handed generous themselves, unless
  declared to branch (read, above). A helper of the harness that passes a budget on to a branching wait
  (`await_live_probe(seconds=5.0)`) is not followed.
* A number named elsewhere under a lower-case or dotted name: a lower-case constant imported from another module,
  an attribute (`transport.SOCKET_TIMEOUT_SECONDS`, `self.timeout`), a lower-case module-level name bound more than
  once, or a local name bound to a number (`limit = 30` before `process.wait(timeout=limit)`). Conversely an
  imported upper-case name bound to a derived value in its own module is read as written.
* A `bounded_wait` frame judged past another wait: a flag it sets that a `require` reads only after a later frame
  (`found = True` in the first, `require(found)` after the second), or a result its caller keeps and tests later
  from a body that returns nothing. A `require` after a frame that judges something else is still taken for the
  frame's judgement, so a grace followed by an unrelated failure is refused. The same holds for a branching journal
  or guest-path wait, and a value its declaration takes at run time (`branches=release_follows`) is read as
  branching whatever it is; a branching wait in a loop of a frame is read as the frame's pace even when that loop
  ends on a count rather than the frame's budget.
* A positional limit of a wait that raises: `Popen.wait(N)` cannot be told from `Event.wait(N)`, which returns,
  so it is read only as a returning wait (refused when an `assert`, a `require` or a failing branch judges it);
  `communicate(input, N)`'s positional limit is not read.
* A returning wait judged later: its result kept in a name and tested afterwards, `select.select`'s positional
  limit, a failure under another helper's name (`require_host`, `self.assertTrue(done.wait(N))`), and a handler
  that records a failure for a later judge (`status = 'hung'`, a `*-stall.txt` file) instead of failing in place.
  The same holds for a written `timeout` keyword: a handler that answers its expiry stops the reading, and what
  follows the `try` is not read (a lifetime's recorded expiry is). Followed as a frame is, the tree's teardown
  graces that escalate before an unrelated failure (`Guest._stop`'s `wait(timeout=20)` after `qmp quit`) would be
  refused; the stage tool's capture composition (a written `timeout`, then `status = 'hung'` and a
  raise) is a recorded expiry this misses.
* A written limit of a wait in a `finally` block, or in an `except` handler that answers a step of its own rather
  than the run's failure, as a teardown's escalation after a passing case does (`Guest._stop`'s wait after
  SIGKILL). Both run after success too, where an expiry that fails ends a run that passed, but the rule cannot
  tell that path from cleanup after a failure, where the expiry decides nothing; it reads neither. A lifetime's
  raising wait there with no expiry handler around it is read all the same: by that same reasoning its expiry
  fails a run that passed, so the refusal is a true verdict. Answer the expiry where the wait stands.
* A program assembled from pieces that do not parse alone or whose limit is filled in by formatting, shell text
  (`timeout 10 sh -c ...`), a limit read from a file or the environment, and a lifetime built on a clock in another
  form: a deadline object (`Deadline.after(N)`), a lifetime read through another name
  (`remaining = end - time.monotonic()`, then `if remaining <= 0:`), or one assigned to an attribute.
* `bounded_seconds(N, ...)` given as a limit: a call, so derived here. Its written first argument is
  `hang_guard_check`'s, where a `# hang guard: <reason>` mark exempts it, so `timeout=bounded_seconds(30, ...)`
  with that mark passes both rules (the tree holds none). This rule itself reads no mark: a `# hang guard` or any
  other comment exempts nothing here.
* Python outside `SCOPES`: the other modules beside the tests and the unit tests. Of them, `vm_transport.py`
  holds nominal defaults it makes generous where they are used (`bounded_seconds(dilated(timeout), ...)`) and
  looks whose running out only loops again: it could not join `SCOPES` with no finding.
* A proxy's method call (`dbus.Interface(proxy, name).Method(...)`, `get_dbus_method`): its shape is any
  call's, so whether it names a timeout cannot be told from it. Nor a bus name, or GDBus flags, handed in under
  another name, nor a bus helper called on a bus connection under a name that does not say so (`connection`,
  handed in).
* A limit that only looks named: `call_blocking(..., timeout=-1)` and `call_async`'s, dbus-python's own value for
  libdbus's default, pass, since only whether the call names a limit is read.
* GDBus beyond a connection's `call_sync` and its own connections: its asynchronous `call(...)`,
  `call_with_unix_fd_list` and `call_with_unix_fd_list_sync` given -1; `Gio.DBusProxy.new_sync` and
  `new_for_bus_sync`, which ask the name's owner and its properties under the default; `bus_own_name` and
  `bus_watch_name`. A GDBus call's written limit (`call_sync(..., 3000, None)`) is not read as a written limit at
  all: only -1 is read, as no limit.
* The process's shared GDBus connection (`Gio.bus_get_sync`, `Gio.bus_get`), which GDBus registers by its own
  Hello: it is the toolkit's connection as much as the program's, as in a real application. GTK opens and
  registers it for its own calls (the appearance producer's settings, the GTK printing path, which must share it
  to observe GTK's calls), so a program cannot register it otherwise, and the rule cannot tell a program that
  only shares it from one that could open its own. Nor are `busctl` and `gdbus call` in shell text read, which
  keep the same 25 seconds.
* A pace on a lifetime's loop whose success leaves the frame's poll from outside that loop is refused:
  `and not seen()` in the poll's test, `if seen(): return True` at the poll's top, `if seen(): break` after the
  pace with a `require(seen(), ...)` after the frame. A success that ends the poll cannot be told from a count or
  a flag that ends it. Test the success inside the pace's own loop (`while time.monotonic() < due: if seen():
  return True`), which keeps the written number. So is a check of something else that fails in the poll
  (`require(alive(), ...)` at its top, a click whose handler raises; canon refuses it too): put the check inside
  the pace's own loop. A settle window's poll is no pace whatever its inner loop tests, so a disturbance check in
  an inner lifetime there is refused: poll the window with no inner lifetime. The reading of what else the poll
  does holds for a lifetime's loop only: an answered raising wait in a frame's poll is that poll's pace whatever
  else the poll does (a count in its test, a flag set in its handler and checked at its top or after it, pass, as
  on canon).
* A returning wait on a lifetime is never taken as answered where it stands: a pace built on one
  (`while not stop.wait(due - time.monotonic())`) is refused when a value is returned after it. Pace on the clock
  (`if time.monotonic() >= due:`).
* Which wait raises its expiry is told by name and handler: a `Popen.wait` under a handler that does not name
  `TimeoutExpired` (`except Exception:`) is read as returning it, and an error a handler keeps by another call
  (`self.record(error)`) as not kept. Either changes only whether a value returned after the handler is read as
  handing the verdict on: the first reads it, the second does not. A later failure judges both. Under a handler
  that names `TimeoutExpired`, an `Event.wait` is judged where it stands (asserted, required, returned), but its
  answer kept in a name and returned later (`ok = ready.wait(...)`, then `return ok`) is not followed. The name
  cannot tell the two waits apart, so the mirror holds too: a `Popen.wait` there returned or asserted where it
  stands (`return process.wait(timeout=...)`, `assert process.wait(timeout=...) == 0`) is refused, as an
  `Event.wait` would be. Keep its status in a name (`code = process.wait(timeout=...)`) and check it inside the
  `try` or return it, which passes; `assert code == 0` after the `try` is refused.
* Every expiry name is read as every wait's expiry: a handler for a different expiry than the wait's
  (`except TimeoutError: pass` around `subprocess.run`, whose `TimeoutExpired` it does not catch) counts as the
  wait's own, so a generic failing handler after it is left out as the expiry's (canon passes the same).
* A raising wait on a lifetime whose expiry no handler in its own function answers is refused, as its written
  twin is by the keyword reading: a helper's bare `subprocess.run(command, timeout=end - time.monotonic())` whose
  caller catches `TimeoutExpired` (answer the expiry in the wait's own function, `except
  subprocess.TimeoutExpired: return False`, which passes); a handler that catches the expiry only under a base or
  library class (`except OSError:` around `urlopen`, `except subprocess.SubprocessError:`,
  `except dbus.exceptions.DBusException:` around `call_blocking`; name the expiry, `except (TimeoutError,
  OSError):`, which passes); a returning wait by another name whose value is kept or dropped
  (`cond.wait_for(ready, timeout=...)`); and `sock.settimeout(end - time.monotonic())` before an answered `recv`.
  An uncaught `process.wait(timeout=...)` is read as an `Event.wait` and passes.
* An expiry a handler keeps for its caller (`errors.append(error)`, `self.error = error`) with nothing after the
  `try` that fails or returns a value passes, though it hands the verdict on as an uncaught expiry does: the kept
  error is not followed to the caller (canon passes it too).
* A grace whose expiry handler escalates and then checks the escalation where it stands (`process.kill()`, then
  `require(gone(process, budget), ...)` or `if not gone(...): raise`) is refused: the handler fails, and the rule
  cannot tell that from the grace's own running out failing. Check the escalation in a nested `try`'s handler
  (`try: process.wait(timeout=budget)` / `except subprocess.TimeoutExpired as error: raise ... from error`) or in a
  helper that raises, which passes. So is a wait whose expiry an inner `try` answers, inside an outer `try` whose
  handler for that expiry fails: the outer handler is read as the wait's own.
* A signal subscription is told by its program, not by its connection: a program that opens a connection of its
  own and subscribes on the shared one is refused too, and one that subscribes on a connection handed in from
  elsewhere is not read. A plain connection's receiver is judged by what its own function does: whether the owner
  it sets is kept up to date as the name changes hands is not read, nor the owner of a sender handed in.
* A peer-to-peer GDBus connection, which has no bus (`DBusConnection.new_sync(stream, guid,
  AUTHENTICATION_SERVER, ...)`), is read as one registered by its own Hello: its subscriptions do work, but are
  refused all the same. No program the rule reads opens one.
"""

from __future__ import annotations

import ast
from typing import Iterable, Mapping
import warnings

from parents_mode_check import image_functions
from tree_check_rule import SCOPES as _SCOPES_OF_THEIR_OWN, TreeCheckRule, ast_number, call_name, own_body_nodes

SCOPES = ("tests/vm/vm_acceptance/",
          # The Codex double, the public portal client, the touchpad service, the Camera client and the logind and
          # UPower oracle the guest runs, and two host fixtures of the unit tests beside the harness.
          "tests/vm/fake_codex.py", "tests/vm/portal_client.py", "tests/vm/interactive_input.py",
          "tests/vm/camera_guest_fixture.py", "tests/vm/power_service_fixture.py",
          "tests/vm/audio_fixture_custody.py", "tests/vm/snapshot_qemu_fixture.py")
RULE = ("a written number of seconds as a wait limit in guest-side test code: a guest starved on a busy host answers "
        "later than any number written for a quiet one; wait for the event itself, or take what is left of the "
        "operation (`event_seconds`), the stage's own `seconds`, or where neither exists the stall budget (`dilated`) "
        "with a failure that names the stall")
DEFAULT_LIMIT_RULE = ("a D-Bus call left to a library's default limit: dbus-python ends a call it tracks after "
                      "libdbus's 25 seconds when the call names no limit, and GDBus a call given -1 after its own, a "
                      "limit no source writes and a loaded guest's service outlasts; name the call's limit, send it "
                      "untracked (`PublicPortal.call`) or call through GDBus with `GLib.MAXINT`")
SUBSCRIPTION_RULE = ("a signal subscription its connection does not serve: GDBus treats a connection the program "
                     "registers by its own Hello as a peer's, sending the bus no AddMatch (no broadcast signal "
                     "arrives) and dropping a subscription that names a sender (it returns 0, with only a warning), "
                     "and dbus-python's plain connection matches a receiver only in the program, sending no AddMatch "
                     "and comparing a well-known sender as written; a wait for the signal runs to its bound or a "
                     "check for its absence passes; add the match by AddMatch and follow the sender's owner, as "
                     "`PublicPortal.receive` does")
#: dbus-python's bus connections: each says Hello to the bus daemon under libdbus's default.
_BUS_CONSTRUCTORS = ("BusConnection", "SessionBus", "SystemBus", "StarterBus")
#: dbus-python's bus helpers, which ask the bus daemon under libdbus's default and take no limit: methods of its bus
#: connections, read only on one (`_on_a_bus`).
_BUS_HELPERS = ("get_name_owner", "name_has_owner", "list_names", "list_activatable_names", "start_service_by_name",
                "activate_name_owner", "watch_name_owner", "add_match_string", "remove_match_string", "request_name",
                "release_name", "get_unix_user")
#: dbus-python's calls that take a limit, and where it stands: (position, keyword).
_LIMITED_CALLS = {"call_blocking": (6, "timeout"), "call_async": (8, "timeout"),
                  "send_message_with_reply": (2, "timeout_s"), "send_message_with_reply_and_block": (1, "timeout_s")}
#: The bus daemon's own name, which no proxy or receiver asks the owner of.
_BUS_DAEMON = "org.freedesktop.DBus"
#: GDBus's own connections, and where their flags stand: made with `MESSAGE_BUS_CONNECTION`, GDBus registers one by a
#: Hello under its default.
_GDBUS_CONNECTIONS = {"new_for_address_sync": 1, "new_for_address": 1, "new_sync": 2, "new": 2}

#: Calls whose positional argument at this index is a wait limit that raises when it runs out.
_LIMIT_ARGUMENTS = {"settimeout": 0, "setdefaulttimeout": 0, "create_connection": 1}
#: Waits that return when they run out; a limit only when that return is made a failure.
_RETURNING_WAITS = ("wait", "poll", "join")
_NO_LIMIT = (0, -1)
#: The `MarginKind` names of a settle window (`margins.MARGIN_BOUNDARY_SENSE`): running out undisturbed is the pass,
#: so its budget keeps its written length. Every other kind bounds a wait for an event.
SETTLE_KINDS = ("JOURNAL_QUIET", "FRAME_QUIET")
#: How deep programs carried as strings in strings are read.
_DEPTH = 3
#: The harness waits that make a written budget generous themselves unless declared to branch, and where their
#: budget stands by position: `wait_for_journal(guest, journal, predicate, seconds)` and the method
#: `guest.wait_for_journal(predicate, seconds)`; `wait_for_guest_path` takes it by keyword alone.
_BRANCHING_WAITS = {"wait_for_journal": (3, 1), "wait_for_guest_path": (None, None)}


def scanned(paths: Iterable[str]) -> list[str]:
    """Every Python file of the harness and the stage tool, and the programs beside the harness `SCOPES` names."""
    return [path for path in paths if path.startswith(SCOPES) and path.endswith(".py")]


def _constants(tree: ast.Module) -> dict[str, float]:
    """The module-level names bound exactly once, to a number."""
    counts: dict[str, int] = {}
    values: dict[str, float] = {}
    for node in ast.walk(tree):
        if isinstance(node, (ast.Assign, ast.AnnAssign, ast.AugAssign)):
            for target in (node.targets if isinstance(node, ast.Assign) else [node.target]):
                if isinstance(target, ast.Name):
                    counts[target.id] = counts.get(target.id, 0) + 1
    for node in tree.body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            value = _number(node.value, {})
            if value is not None:
                values[node.targets[0].id] = value
        elif isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name) and node.value is not None:
            value = _number(node.value, {})
            if value is not None:
                values[node.target.id] = value
    return {name: value for name, value in values.items() if counts.get(name) == 1}


def _number(node: ast.AST, constants: Mapping[str, float]) -> float | None:
    """The number `node` always is, when the source writes it."""
    return ast_number(node, constants, floor_div=True)


def _named(tree: ast.Module, constants: Mapping[str, float]) -> frozenset[str]:
    """The upper-case names this module binds at its top level to something that is not a number: derived, so not
    written (`BUDGET = dilated(30)`)."""
    return frozenset(target.id for node in tree.body
                     if isinstance(node, (ast.Assign, ast.AnnAssign)) and node.value is not None
                     and _number(node.value, constants) is None
                     for target in (node.targets if isinstance(node, ast.Assign) else [node.target])
                     if isinstance(target, ast.Name) and target.id.isupper())


def _written(node: ast.AST, constants: Mapping[str, float],
             derived: frozenset[str] = frozenset()) -> float | str | None:
    """The written number a limit can be, whatever else it may be: the number itself, a branch of a conditional or
    an `or`, or an argument of `min`, which caps every other one. An upper-case name the module does not bind to
    something else is a constant, wherever it was bound (`ACTION_OUTCOME_TIMEOUT`, imported): its name stands for
    the number."""
    value = _number(node, constants)
    if value is not None:
        return None if value in _NO_LIMIT else value
    if isinstance(node, ast.Name) and node.id.isupper() and node.id not in derived:
        return node.id
    if isinstance(node, ast.IfExp):
        branches = (node.body, node.orelse)
    elif isinstance(node, ast.BoolOp):
        branches = tuple(node.values)
    elif isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "min":
        branches = tuple(node.args)
    else:
        return None
    for branch in branches:
        value = _written(branch, constants, derived)
        if value is not None:
            return value
    return None


def _name(call: ast.Call) -> str:
    return call_name(call.func)


#: Calls that fail in place as a `raise` does: the VM harness's `require(condition, ...)`, a test's `fail`, and an
#: exit with a failing status.
_FAILING_CALLS = ("require", "fail", "exit", "_exit")


def _fails(node: ast.AST) -> bool:
    """Whether this one node fails in place: a `raise`, an `assert`, or a call of `_FAILING_CALLS`, apart from an
    exit with no status or status 0, which ends quietly."""
    if isinstance(node, (ast.Raise, ast.Assert)):
        return True
    if not isinstance(node, ast.Call) or _name(node) not in _FAILING_CALLS:
        return False
    if _name(node) in ("exit", "_exit"):
        return not ((not node.args and not node.keywords) or (
            len(node.args) == 1 and isinstance(node.args[0], ast.Constant) and node.args[0].value in (0, None)))
    return True


def _own_expressions(statement: ast.stmt) -> Iterable[ast.AST]:
    """The nodes of a statement's own expressions: not those of the statements nested in it, nor a lambda's body."""
    pending = [value for _field, field in ast.iter_fields(statement)
               for value in (field if isinstance(field, list) else [field]) if isinstance(value, ast.expr)]
    while pending:
        node = pending.pop()
        yield node
        if not isinstance(node, ast.Lambda):
            pending.extend(ast.iter_child_nodes(node))


def _raises(statements: list[ast.stmt]) -> bool:
    return any(_fails(node) for statement in statements for node in ast.walk(statement))


def _failing_waits(tree: ast.AST, names: tuple[str, ...] = _RETURNING_WAITS) -> set[int]:
    """The returning waits whose running out is made a failure, by node identity."""
    failing: set[int] = set()

    def calls(node: ast.AST) -> list[ast.Call]:
        return [child for child in ast.walk(node)
                if isinstance(child, ast.Call) and _name(child) in names]

    for node in ast.walk(tree):
        if isinstance(node, ast.Assert):
            failing.update(id(call) for call in calls(node.test))
        elif isinstance(node, ast.Call) and _name(node) == "require" and node.args:
            failing.update(id(call) for call in calls(node.args[0]))
        elif isinstance(node, (ast.If, ast.While)):
            negated = isinstance(node.test, ast.UnaryOp) and isinstance(node.test.op, ast.Not)
            expiry = node.body if negated else node.orelse
            if _raises(expiry):
                failing.update(id(call) for call in calls(node.test))
    return failing


#: What an expiry may be caught as: the subprocess, socket, queue and download expiries, and a handler for every
#: error.
_EXPIRY = ("TimeoutExpired", "TimeoutError", "timeout", "Empty", "URLError", "Exception", "BaseException")


def _exception_names(expression: ast.expr | None) -> list[str]:
    """The names of the exceptions a handler or `suppress` catches; a bare `except` catches every one."""
    if expression is None:
        return ["BaseException"]
    parts = expression.elts if isinstance(expression, ast.Tuple) else [expression]
    return [part.attr if isinstance(part, ast.Attribute) else getattr(part, "id", "") for part in parts]


def _raises_directly(statements: list[ast.stmt]) -> bool:
    """Whether running these statements fails in place (`_fails`): in them or in their branches, not in the handler
    of a `try` nested in them (that one belongs to the nested wait) and not in a nested function."""
    for statement in statements:
        if isinstance(statement, (ast.Raise, ast.Assert)):
            return True
        if isinstance(statement, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            continue
        if isinstance(statement, ast.Try):
            if _raises_directly(statement.body + statement.orelse + statement.finalbody):
                return True
            continue
        if any(_fails(node) for node in _own_expressions(statement)):
            return True
        for field in ("body", "orelse"):
            if _raises_directly(getattr(statement, field, None) or []):
                return True
    return False


def _quiet(tree: ast.AST) -> set[int]:
    """The calls whose running out decides nothing in place, by node identity: inside a `try` whose handler for an
    expiry does not fail (it escalates, records, loops again or does nothing), the tests of an `if`/`while` whose
    expiry branch does not fail, and every call of cleanup (an `except` handler or a `finally` block), where the
    outcome is already decided."""
    quiet: set[int] = set()

    def calls(nodes):
        return {id(call) for node in nodes for call in ast.walk(node) if isinstance(call, ast.Call)}

    for node in ast.walk(tree):
        if isinstance(node, ast.Try):
            for handler in node.handlers:
                if (any(name in _EXPIRY for name in _exception_names(handler.type))
                        and not _raises_directly(handler.body)):
                    quiet |= calls(node.body)
                quiet |= calls(handler.body)
            quiet |= calls(node.finalbody)
        elif isinstance(node, (ast.With, ast.AsyncWith)):
            if any(isinstance(item.context_expr, ast.Call) and _name(item.context_expr) == "suppress"
                   and any(name in _EXPIRY for argument in item.context_expr.args
                           for name in _exception_names(argument))
                   for item in node.items):
                quiet |= calls(node.body)
        elif isinstance(node, (ast.If, ast.While)):
            negated = isinstance(node.test, ast.UnaryOp) and isinstance(node.test.op, ast.Not)
            test = node.test.operand if negated else node.test
            if isinstance(test, ast.Call) and not _raises_directly(node.body if negated else node.orelse):
                quiet.add(id(test))
    return quiet


def _own_nodes(nodes: Iterable[ast.AST]) -> Iterable[ast.AST]:
    """These nodes and everything in them, apart from what a nested function, class or lambda holds."""
    return own_body_nodes(nodes, stop=_SCOPES_OF_THEIR_OWN, include_stop=True)


def _followers(statement: ast.stmt, parents: Mapping[int, ast.AST],
               pace=lambda _loop: False) -> Iterable[ast.stmt]:
    """The statements that run after `statement`: the rest of its own block, then the rest of the block around each
    statement that holds it in turn, up to the end of its function, class or module, or up to the end of a loop for
    which `pace` says that going round it again is all running out does."""
    while True:
        parent = parents.get(id(statement))
        if parent is None:
            return
        for field in ("body", "orelse", "finalbody"):
            block = getattr(parent, field, None)
            if isinstance(block, list) and any(item is statement for item in block):
                yield from block[[id(item) for item in block].index(id(statement)) + 1:]
                break
        if isinstance(parent, (*_SCOPES_OF_THEIR_OWN, ast.Module)):
            return
        if isinstance(parent, (ast.While, ast.For, ast.AsyncFor)) and pace(parent):
            return
        statement = parent


def _hands_on(node: ast.AST) -> bool:
    """A `return` with a value: what the wait saw goes to a caller, which judges it."""
    return (isinstance(node, ast.Return) and node.value is not None
            and not (isinstance(node.value, ast.Constant) and node.value.value is None))


def _failing_frames(tree: ast.AST) -> set[int]:
    """The `bounded_wait` frames whose running out may fail, by node identity.

    A frame does not fail by itself: its body polls `.expired`, and what follows judges. So its running out is taken
    to fail when its body fails in place (`_fails`) or hands a value on to its caller, or when a statement that runs
    after it does (`_followers`), up to the first that opens another bounded wait: what follows that one is that
    wait's judgement. A frame this cannot follow (not a `with` item of its own) is taken to fail."""
    parents = {id(child): node for node in ast.walk(tree) for child in ast.iter_child_nodes(node)}
    failing: set[int] = set()
    for call in ast.walk(tree):
        if not (isinstance(call, ast.Call) and _name(call) == "bounded_wait"):
            continue
        item = parents.get(id(call))
        frame = parents.get(id(item)) if isinstance(item, ast.withitem) and item.context_expr is call else None
        if not isinstance(frame, (ast.With, ast.AsyncWith)):
            failing.add(id(call))
            continue
        judged = any(_fails(node) or _hands_on(node) for node in _own_nodes(frame.body))
        for later in ([] if judged else _followers(frame, parents)):
            if any(isinstance(node, ast.Call) and _name(node) == "bounded_wait" for node in _own_nodes([later])):
                break
            if any(_fails(node) for node in _own_nodes([later])):
                judged = True
                break
        if judged:
            failing.add(id(call))
    return failing


def _budget(call: ast.Call) -> ast.AST | None:
    """The budget of a `bounded_wait(kind, budget)` frame that bounds a wait for an event; None for a settle window,
    whose undisturbed running out is the pass and keeps its written length."""
    kind = call.args[0] if call.args else next((item.value for item in call.keywords if item.arg == "kind"), None)
    if (kind.attr if isinstance(kind, ast.Attribute) else getattr(kind, "id", "")) in SETTLE_KINDS:
        return None
    return call.args[1] if len(call.args) > 1 else next(
        (item.value for item in call.keywords if item.arg == "budget"), None)


def _branching_budget(call: ast.Call) -> ast.AST | None:
    """The budget of a journal or guest-path wait declared to branch, which keeps its written seconds; None for any
    other call, and for one of these helpers that makes its budget generous itself."""
    positions = _BRANCHING_WAITS.get(_name(call))
    declared = next((item.value for item in call.keywords if item.arg == "branches"), None)
    if positions is None or declared is None or (isinstance(declared, ast.Constant) and declared.value is False):
        return None
    keyword = next((item.value for item in call.keywords if item.arg == "seconds"), None)
    if keyword is not None:
        return keyword
    # A method call takes (predicate, seconds); the function, also called through its module
    # (`journal.wait_for_journal(guest, ...)`), takes (guest, journal, predicate, seconds).
    method = isinstance(call.func, ast.Attribute) and len(call.args) < 3
    index = positions[1] if method else positions[0]
    return call.args[index] if index is not None and len(call.args) > index else None


def _opens_a_wait(nodes: Iterable[ast.AST]) -> bool:
    """Whether these nodes open another wait: a `bounded_wait` frame or a journal or guest-path wait."""
    return any(isinstance(node, ast.Call) and _name(node) in ("bounded_wait", *_BRANCHING_WAITS) for node in nodes)


def _frame_holds(node: ast.AST, parents: Mapping[int, ast.AST]) -> bool:
    """Whether a `bounded_wait` frame of the same function holds this node."""
    while True:
        node = parents.get(id(node))
        if node is None or isinstance(node, (*_SCOPES_OF_THEIR_OWN, ast.Module)):
            return False
        if isinstance(node, (ast.With, ast.AsyncWith)) and any(
                isinstance(item.context_expr, ast.Call) and _name(item.context_expr) == "bounded_wait"
                for item in node.items):
            return True


def _failing_branches(tree: ast.AST) -> set[int]:
    """The journal and guest-path waits declared to branch whose running out may fail, by node identity.

    In place, as a returning wait is judged (`_failing_waits`), or handed on: returned, in a lambda, or returned
    by the branch an `if` or `while` on it takes on a miss. After the call's own statement, as a frame is
    (`_failing_frames`), up to the first statement that opens another wait, and not past a loop that a
    `bounded_wait` frame holds: running out there is the frame's pace."""
    parents = {id(child): node for node in ast.walk(tree) for child in ast.iter_child_nodes(node)}
    in_place = _failing_waits(tree, names=tuple(_BRANCHING_WAITS))
    failing: set[int] = set()
    for call in ast.walk(tree):
        if not (isinstance(call, ast.Call) and _branching_budget(call) is not None):
            continue
        if id(call) in in_place:
            failing.add(id(call))
            continue
        statement: ast.AST = call
        handed_on = False
        while not isinstance(statement, ast.stmt):
            statement = parents[id(statement)]
            handed_on = handed_on or isinstance(statement, ast.Lambda)
        if handed_on or isinstance(statement, ast.Return):
            failing.add(id(call))
            continue
        if isinstance(statement, (ast.If, ast.While)) and any(each is call for each in ast.walk(statement.test)):
            negated = isinstance(statement.test, ast.UnaryOp) and isinstance(statement.test.op, ast.Not)
            if any(_hands_on(each) for each in _own_nodes(statement.body if negated else statement.orelse)):
                failing.add(id(call))
                continue
        for later in _followers(statement, parents, pace=lambda loop: _frame_holds(loop, parents)):
            if _opens_a_wait(_own_nodes([later])):
                break
            if any(_fails(node) for node in _own_nodes([later])):
                failing.add(id(call))
                break
    return failing


def _say(value: float | str) -> str:
    return value if isinstance(value, str) else f"{value:g}"


def _decides_nothing(function: ast.AST, parameter: str, quiet: set[int]) -> bool:
    """Whether every use of `parameter` in `function` is an argument of a call whose running out decides nothing
    (`_quiet`), as a cleanup ladder's own grace is: then the parameter's written default decides nothing either."""
    covered = {id(node) for call in ast.walk(function) if isinstance(call, ast.Call) and id(call) in quiet
               for argument in [*call.args, *(keyword.value for keyword in call.keywords)]
               for node in ast.walk(argument)}
    return all(id(node) in covered for statement in function.body for node in ast.walk(statement)
               if isinstance(node, ast.Name) and node.id == parameter)


#: The reads of a monotonic clock a written lifetime is built on.
_CLOCKS = ("monotonic", "perf_counter")


def _clock_read(node: ast.AST) -> bool:
    return isinstance(node, ast.Call) and _name(node) in _CLOCKS and not node.args and not node.keywords


def _reads(node: ast.AST, name: str) -> bool:
    return any(isinstance(read, ast.Name) and read.id == name for read in ast.walk(node))


def _breaks(statements: list[ast.stmt]) -> bool:
    """Whether these statements leave the loop around them: a `break` not inside a loop of their own."""
    pending: list[ast.AST] = list(statements)
    while pending:
        node = pending.pop()
        if isinstance(node, ast.Break):
            return True
        if not isinstance(node, (ast.While, ast.For, ast.AsyncFor, *_SCOPES_OF_THEIR_OWN)):
            pending.extend(ast.iter_child_nodes(node))
    return False


def _loop_around(node: ast.AST, parents: Mapping[int, ast.AST]) -> ast.AST | None:
    """The innermost loop of the same function that holds this node."""
    while True:
        node = parents.get(id(node))
        if node is None or isinstance(node, (*_SCOPES_OF_THEIR_OWN, ast.Module)):
            return None
        if isinstance(node, (ast.While, ast.For, ast.AsyncFor)):
            return node


def _judged_after(statement: ast.stmt, parents: Mapping[int, ast.AST], *, values: bool = False) -> bool:
    """Whether what runs after `statement`, up to the end of its function (`_followers`), fails in place, as what
    follows a frame judges it; with `values`, or returns a value, which hands the verdict on to a caller. When the
    statement stands in its frame's pace (`_frame_pace`) the reading stops at the end of the frame's poll: running
    out there goes round under the frame's budget, and what follows that loop is the frame's judgement."""
    pace = _frame_pace(statement, parents)
    return any(_fails(each) or (values and _hands_on(each))
               for later in _followers(statement, parents, pace=lambda loop: loop is pace)
               for each in _own_nodes([later]))


def _polls_its_frame(loop: ast.AST, parents: Mapping[int, ast.AST]) -> bool:
    """Whether a loop is the own poll of a `bounded_wait` frame of the same function that holds it, and that frame
    bounds a wait for an event: a `while` whose test is that frame's expiry alone (`with bounded_wait(...) as wait:`
    ... `while not wait.expired:`), the frame's kind not a settle window (`_budget`), whose budget is written and
    unread."""
    if not (isinstance(loop, ast.While) and isinstance(loop.test, ast.UnaryOp) and isinstance(loop.test.op, ast.Not)
            and isinstance(loop.test.operand, ast.Attribute) and loop.test.operand.attr == "expired"
            and isinstance(loop.test.operand.value, ast.Name)):
        return False
    polled = loop.test.operand.value.id
    node = parents.get(id(loop))
    while node is not None and not isinstance(node, (*_SCOPES_OF_THEIR_OWN, ast.Module)):
        if isinstance(node, (ast.With, ast.AsyncWith)):
            for item in node.items:
                if (isinstance(item.context_expr, ast.Call) and _name(item.context_expr) == "bounded_wait"
                        and isinstance(item.optional_vars, ast.Name) and item.optional_vars.id == polled):
                    return _budget(item.context_expr) is not None
        node = parents.get(id(node))
    return False


def _frame_pace(node: ast.AST, parents: Mapping[int, ast.AST]) -> ast.AST | None:
    """The frame's own poll (`_polls_its_frame`) around this node that goes round again whatever the node ends with:
    nothing in the poll's body but the node's own statement returns, breaks out of the poll or fails, before the
    node or after it (the body runs again on the next round, so a check before the node runs after its running out
    too). Running out of a lifetime there is the frame's pace, under the frame's budget. None anywhere else: in a
    count or item loop, a poll ended or left otherwise, or a settle window's poll, running out decides what
    follows, and the lifetime is read as ever."""
    statement: ast.AST = node
    while not isinstance(statement, ast.stmt):
        statement = parents[id(statement)]
    loop = _loop_around(statement, parents)
    while loop is not None and not _polls_its_frame(loop, parents):
        loop = _loop_around(loop, parents)
    if loop is None:
        return None
    own = {id(each) for each in _own_nodes([statement])}
    leaves = any(id(each) not in own and (
        isinstance(each, ast.Return) or _fails(each)
        or (isinstance(each, ast.Break) and _loop_around(each, parents) is loop))
        for each in _own_nodes(loop.body))
    return None if leaves else loop


def _in_a_frame_poll(statement: ast.AST, parents: Mapping[int, ast.AST]) -> bool:
    """Whether a loop of the same function polls a `bounded_wait` frame that holds it (a `while` whose test reads
    that frame's `.expired`, whatever else it reads, of any kind) around this statement. An answered wait there is
    read as canon reads every answered wait: running out goes round under the frame's budget."""
    loop = _loop_around(statement, parents)
    while loop is not None:
        if isinstance(loop, ast.While):
            polled = {each.value.id for each in ast.walk(loop.test) if isinstance(each, ast.Attribute)
                      and each.attr == "expired" and isinstance(each.value, ast.Name)}
            node = parents.get(id(loop))
            while node is not None and not isinstance(node, (*_SCOPES_OF_THEIR_OWN, ast.Module)):
                if isinstance(node, (ast.With, ast.AsyncWith)) and any(
                        isinstance(item.context_expr, ast.Call) and _name(item.context_expr) == "bounded_wait"
                        and isinstance(item.optional_vars, ast.Name) and item.optional_vars.id in polled
                        for item in node.items):
                    return True
                node = parents.get(id(node))
        loop = _loop_around(loop, parents)
    return False


def _lifetime_only(test: ast.expr, name: str) -> bool:
    """Whether a loop's test reads the lifetime `name` and nothing the loop waits for: a comparison of the lifetime
    with clock reads (`time.monotonic() < end`)."""
    return isinstance(test, ast.Compare) and _reads(test, name) and all(
        _clock_read(call) for call in ast.walk(test) if isinstance(call, ast.Call))


def _breaks_otherwise(statements: list[ast.stmt], name: str) -> bool:
    """Whether these statements leave the loop around them other than by an `if` on the lifetime `name`."""
    pending: list[ast.AST] = list(statements)
    while pending:
        node = pending.pop()
        if isinstance(node, ast.Break):
            return True
        if isinstance(node, ast.If) and _reads(node.test, name):
            continue
        if not isinstance(node, (ast.While, ast.For, ast.AsyncFor, *_SCOPES_OF_THEIR_OWN)):
            pending.extend(ast.iter_child_nodes(node))
    return False


def _ends_on_more(loop: ast.AST, name: str) -> bool:
    """Whether a loop the lifetime `name` ends also ends on what it waits for: a `for` loop's items, a test that
    holds more than the lifetime (`while time.monotonic() < end and not look()`, `while not ready()`), or a
    `break` other than one an `if` on the lifetime takes."""
    if not isinstance(loop, ast.While):
        return True
    test = loop.test
    if not (isinstance(test, ast.Constant) and test.value) and not _lifetime_only(test, name):
        return True
    return _breaks_otherwise(loop.body, name)


def _loop_judged(loop: ast.AST, name: str, parents: Mapping[int, ast.AST]) -> bool:
    """Whether a loop that running out of the lifetime `name` ends judges it. Its body and `else` are read as a
    frame's body is: one that fails in place or returns a value judges it. After it, a statement that fails in
    place judges it; and when the loop also ends on what it waits for (`_ends_on_more`), so does a returned value,
    which hands on whether that came. A loop only the lifetime ends (a pace, a collection window) is no wait, and
    what its function returns afterwards is what the run saw. In its frame's pace (`_frame_pace`) the loop is that
    pace: what its body returns is the frame's, and only its `else`, run on its own expiry, and what follows it
    before the frame's poll goes round again judge it."""
    body = [] if _frame_pace(loop, parents) is not None else loop.body
    return (any(_fails(each) or _hands_on(each) for each in _own_nodes([*body, *loop.orelse]))
            or _judged_after(loop, parents, values=_ends_on_more(loop, name)))


def _waits_on(call: ast.Call) -> bool:
    """A call that waits for at most what its arguments say: a returning wait, a socket's limit, `select`, or any
    call given a `timeout`."""
    return (_name(call) in (*_RETURNING_WAITS, *_LIMIT_ARGUMENTS, "select")
            or any(keyword.arg == "timeout" for keyword in call.keywords))


#: The calls a handler hands a caught error to and so keeps it for later: a container's.
_KEEPING_CALLS = ("append", "appendleft", "add", "extend", "insert", "put", "put_nowait")


def _keeps(handler: ast.ExceptHandler) -> bool:
    """Whether a handler keeps the error it caught for later: it assigns the name bound to it, returns or yields
    it, or hands it to a container (`_KEEPING_CALLS`). A handler that only logs it keeps nothing."""
    if not handler.name:
        return False
    for node in _own_nodes(handler.body):
        if isinstance(node, (ast.Assign, ast.AugAssign, ast.AnnAssign, ast.Return, ast.Yield, ast.YieldFrom)) and (
                node.value is not None and _reads(node.value, handler.name)):
            return True
        if (isinstance(node, ast.Call) and _name(node) in _KEEPING_CALLS
                and any(_reads(argument, handler.name) for argument in node.args)):
            return True
    return False


def _expiry_answered(tree: ast.AST) -> dict[int, ast.stmt]:
    """The waits whose expiry a handler answers where they stand, by node identity, each with the statement that
    answers it: a wait that reports its expiry by raising, in the body of a `try` whose every handler for an expiry
    neither fails (`_raises_directly`) nor keeps the error it caught (`_keeps`), or of a
    `with contextlib.suppress(...)` of an expiry. `join`, `poll` and `select` report their expiry by returning, and
    so does `wait` (`Event.wait`) unless the handler or the `suppress` names `TimeoutExpired`, which
    `Popen.wait(timeout=...)` raises. What runs after that statement still judges the expiry it recorded
    (`_lifetime_judged`)."""
    answered: dict[int, ast.stmt] = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.Try):
            handlers = _expiry_handlers(node)
            if handlers and all(not _raises_directly(handler.body) and not _keeps(handler) for handler in handlers):
                caught = [name for handler in handlers for name in _exception_names(handler.type)]
                answered.update(dict.fromkeys(_raising_waits(node.body, caught), node))
        elif isinstance(node, (ast.With, ast.AsyncWith)) and _suppresses_an_expiry(node):
            suppressed = [name for item in node.items if isinstance(item.context_expr, ast.Call)
                          for argument in item.context_expr.args for name in _exception_names(argument)]
            answered.update(dict.fromkeys(_raising_waits(node.body, suppressed), node))
    return answered


#: The handlers that catch every error, and so an expiry with it.
_GENERIC = ("Exception", "BaseException")


def _expiry_handlers(node: ast.Try) -> list[ast.ExceptHandler]:
    """A `try`'s handlers that an expiry reaches (`_EXPIRY`). Python hands an error to the first handler that catches
    it, so a generic handler (`except Exception:`, a bare `except`) after one that names an expiry never sees it."""
    handlers: list[ast.ExceptHandler] = []
    named = False
    for handler in node.handlers:
        names = _exception_names(handler.type)
        if not any(name in _EXPIRY for name in names):
            continue
        if all(name in _GENERIC for name in names):
            if not named:
                handlers.append(handler)
        else:
            named = True
            handlers.append(handler)
    return handlers


def _raising_waits(nodes: list[ast.stmt], names: list[str]) -> set[int]:
    """The calls in these statements that may report an expiry by raising it, by node identity, under handlers or a
    `suppress` that catch `names`: not `join`, `poll` or `select`, which return it, nor `wait` unless `names` hold
    `TimeoutExpired`, which `Popen.wait` raises (`Event.wait` returns it)."""
    returning = ("join", "poll", "select", *(() if "TimeoutExpired" in names else ("wait",)))
    return {id(call) for node in nodes for call in ast.walk(node)
            if isinstance(call, ast.Call) and _name(call) not in returning}


def _expiry_unanswered(tree: ast.AST) -> set[int]:
    """The waits that may raise their expiry with no expiry handler and no `suppress` of an expiry around them in
    their function, by node identity (not `join`, `poll`, `select` or `wait`, which return it, nor a call whose value
    or its `not` is the whole test of an `if` or `while`, which returns it there, as `_quiet` reads it): the expiry
    goes to the caller as an exception, which hands the verdict on as a returned value does. A handler that catches
    no expiry the rule names (`_EXPIRY`) answers nothing of it."""
    parents = {id(child): node for node in ast.walk(tree) for child in ast.iter_child_nodes(node)}
    unanswered: set[int] = set()
    for call in ast.walk(tree):
        if not isinstance(call, ast.Call) or _name(call) in ("join", "poll", "select", "wait"):
            continue
        child: ast.AST = call
        node = parents.get(id(call))
        test = node if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.Not) else call
        holder = parents.get(id(test))
        if isinstance(holder, (ast.If, ast.While)) and holder.test is test:
            continue
        answered = False
        while node is not None and not isinstance(node, (*_SCOPES_OF_THEIR_OWN, ast.Module)):
            if ((isinstance(node, ast.Try) and _expiry_handlers(node))
                    or (isinstance(node, (ast.With, ast.AsyncWith)) and _suppresses_an_expiry(node))) and any(
                    statement is child for statement in node.body):
                answered = True
                break
            child, node = node, parents.get(id(node))
        if not answered:
            unanswered.add(id(call))
    return unanswered


def _expiry_fails(tree: ast.AST) -> set[int]:
    """The waits whose own expiry handler fails in place, by node identity: a wait that reports its expiry by
    raising (`_raising_waits`), in the body of a `try` with a handler for an expiry that fails (`_raises_directly`:
    `raise ... from error`, a bare `raise`, `require(False, ...)`, a raise under an `if`). Its running out fails
    there."""
    failing: set[int] = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Try):
            handlers = [handler for handler in _expiry_handlers(node) if _raises_directly(handler.body)]
            if handlers:
                caught = [name for handler in handlers for name in _exception_names(handler.type)]
                failing |= _raising_waits(node.body, caught)
    return failing


def _suppresses_an_expiry(node: ast.With | ast.AsyncWith) -> bool:
    """Whether a `with` holds a `contextlib.suppress(...)` of an expiry."""
    return any(isinstance(item.context_expr, ast.Call) and _name(item.context_expr) == "suppress"
               and any(name in _EXPIRY for argument in item.context_expr.args for name in _exception_names(argument))
               for item in node.items)


def _lifetime_judged(node: ast.AST, name: str, parents: Mapping[int, ast.AST],
                     answered: Mapping[int, ast.stmt], handled: frozenset[int] | set[int] = frozenset()) -> bool:
    """Whether running out of the lifetime `name` is judged at `node`: the test of a `while` whose loop judges it
    (`_loop_judged`); the test of an `if` with a branch that fails in place, returns a value, or leaves a loop that
    judges it; or a wait whose arguments read it that is returned, fails where it stands, or after which the run
    fails or returns a value. A wait whose expiry a handler answers (`answered`) is judged by a statement after the
    answering `try` or `with` that fails in place, the check of the expiry it recorded, and a `wait` answered so
    also where it stands, as an `Event.wait` there returns its expiry. Answered inside a frame's poll
    (`_in_a_frame_poll`), only the latter: the wait is that poll's pace. A wait whose own expiry handler fails, or
    whose expiry no handler or `suppress` answers in its function (`handled`), is judged where it stands: its
    running out fails there or goes to the caller as an exception."""
    if isinstance(node, ast.While) and _reads(node.test, name):
        return _loop_judged(node, name, parents)
    if isinstance(node, ast.If) and _reads(node.test, name):
        loop = _loop_around(node, parents)
        return any(_raises_directly(branch) or any(_hands_on(each) for each in _own_nodes(branch))
                   or (loop is not None and _breaks(branch) and _loop_judged(loop, name, parents))
                   for branch in (node.body, node.orelse))
    if isinstance(node, ast.Call) and _waits_on(node) and any(
            _reads(argument, name) for argument in (*node.args, *(keyword.value for keyword in node.keywords))):
        statement: ast.AST = node
        while not isinstance(statement, ast.stmt):
            statement = parents[id(statement)]
        in_place = (id(node) in handled or isinstance(statement, ast.Return)
                    or any(_fails(each) for each in _own_nodes([statement])))
        if id(node) in answered:
            # A `wait` is answered as Popen.wait's; an Event.wait there returns its expiry where it stands.
            if _in_a_frame_poll(answered[id(node)], parents):
                # A raising wait has no loop of its own: answered in a frame's poll, it is that poll's pace.
                return _name(node) == "wait" and in_place
            return (_name(node) == "wait" and in_place) or _judged_after(answered[id(node)], parents)
        return in_place or _judged_after(statement, parents, values=True)
    return False


def _lifetimes(tree: ast.AST, constants: Mapping[str, float],
               derived: frozenset[str]) -> dict[int, tuple[str, float | str]]:
    """The lifetimes written from a clock read whose running out is judged, by node identity, as (name, written).

    `name = <monotonic read> + N`, N written (`_written`), judged where `_lifetime_judged` says, in the function
    that binds it: running out fails there or hands a value on to a caller, as a frame's is read."""
    parents = {id(child): node for node in ast.walk(tree) for child in ast.iter_child_nodes(node)}
    answered = _expiry_answered(tree)
    handled = _expiry_fails(tree) | _expiry_unanswered(tree)
    found: dict[int, tuple[str, float | str]] = {}
    for node in ast.walk(tree):
        if not (isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name)
                and isinstance(node.value, ast.BinOp) and isinstance(node.value.op, ast.Add)):
            continue
        left, right = node.value.left, node.value.right
        limit = right if _clock_read(left) else left if _clock_read(right) else None
        value = None if limit is None else _written(limit, constants, derived)
        if value is None:
            continue
        name = node.targets[0].id
        scope = node
        while id(scope) in parents and not isinstance(scope, (ast.FunctionDef, ast.AsyncFunctionDef)):
            scope = parents[id(scope)]
        if any(_lifetime_judged(each, name, parents, answered, handled) for each in _own_nodes(scope.body)):
            found[id(node)] = (name, value)
    return found


def _sites(source: str, *, first_line: int, depth: int, skip_image: bool) -> list[tuple[int, str]]:
    """Every written wait limit of one Python program, as (line, what), and of the programs its strings carry."""
    with warnings.catch_warnings():
        # A string that only looks like a program may hold escapes Python would warn about.
        warnings.simplefilter("ignore", SyntaxWarning)
        tree = ast.parse(source)
    constants = _constants(tree)
    derived = _named(tree, constants)
    failing = _failing_waits(tree)
    frames = _failing_frames(tree)
    branches = _failing_branches(tree)
    lifetimes = _lifetimes(tree, constants, derived)
    quiet = _quiet(tree)
    image = image_functions(tree) if skip_image else set()
    found: list[tuple[int, str]] = []
    documentation = {id(node.value) for node in ast.walk(tree)
                     if isinstance(node, ast.Expr) and isinstance(node.value, ast.Constant)}

    def visit(node: ast.AST, prefix: str) -> None:
        for child in ast.iter_child_nodes(node):
            if isinstance(child, ast.ClassDef):
                visit(child, prefix + child.name + ".")
                continue
            if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)):
                if prefix + child.name not in image:
                    arguments = child.args
                    positional = arguments.posonlyargs + arguments.args
                    defaults = list(zip(positional[len(positional) - len(arguments.defaults):], arguments.defaults))
                    defaults += [(name, value) for name, value in zip(arguments.kwonlyargs, arguments.kw_defaults)
                                 if value is not None]
                    for parameter, default in defaults:
                        value = _written(default, constants, derived) if parameter.arg == "timeout" else None
                        if value is not None and not _decides_nothing(child, parameter.arg, quiet):
                            found.append((first_line + child.lineno - 1,
                                          f"{child.name}(timeout=...) defaults to {_say(value)} written seconds"))
                    visit(child, prefix + child.name + ".")
                continue
            line = first_line + getattr(child, "lineno", 1) - 1
            if id(child) in lifetimes:
                name, value = lifetimes[id(child)]
                found.append((line, f"{name} lasts {_say(value)} written seconds from a clock read, "
                                    "and running out fails"))
            if isinstance(child, ast.Call):
                name = _name(child)
                index = _LIMIT_ARGUMENTS.get(name)
                # A socket keeps its limit for every later wait on it, which no handler here decides: read wherever.
                limits = [keyword.value for keyword in child.keywords
                          if keyword.arg == "timeout" and (index is not None or id(child) not in quiet)]
                if index is not None and len(child.args) > index:
                    limits.append(child.args[index])
                if name in _RETURNING_WAITS and id(child) in failing and child.args:
                    limits.append(child.args[0])
                if name == "bounded_wait" and id(child) in frames and _budget(child) is not None:
                    limits.append(_budget(child))
                if id(child) in branches:
                    limits.append(_branching_budget(child))
                for limit in limits:
                    value = _written(limit, constants, derived)
                    if value is not None:
                        found.append((line, f"{name}(...) waits at most {_say(value)} written seconds"))
            if (depth < _DEPTH and isinstance(child, ast.Constant) and isinstance(child.value, str)
                    and id(child) not in documentation and "(" in child.value):
                try:
                    found.extend(_sites(child.value, first_line=line, depth=depth + 1, skip_image=False))
                except (SyntaxError, ValueError):
                    pass
            visit(child, prefix)

    visit(tree, "")
    return found


def _texts(tree: ast.Module) -> dict[str, str]:
    """The module-level names bound exactly once, to a string."""
    counts: dict[str, int] = {}
    for node in ast.walk(tree):
        if isinstance(node, (ast.Assign, ast.AnnAssign, ast.AugAssign)):
            for target in (node.targets if isinstance(node, ast.Assign) else [node.target]):
                if isinstance(target, ast.Name):
                    counts[target.id] = counts.get(target.id, 0) + 1
    return {node.targets[0].id: node.value.value for node in tree.body
            if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name)
            and isinstance(node.value, ast.Constant) and isinstance(node.value.value, str)
            and counts.get(node.targets[0].id) == 1}


def _argument(call: ast.Call, index: int | None, *keywords: str) -> ast.AST | None:
    """The argument at `index`, or under one of `keywords`."""
    for keyword in call.keywords:
        if keyword.arg in keywords:
            return keyword.value
    return call.args[index] if index is not None and len(call.args) > index else None


def _well_known(node: ast.AST | None, texts: Mapping[str, str]) -> bool:
    """Whether a bus name is written well-known: not a unique name and not the bus daemon's own."""
    value = node.value if isinstance(node, ast.Constant) else texts.get(getattr(node, "id", ""))
    return isinstance(value, str) and not value.startswith(":") and value != _BUS_DAEMON


def _gdbus_connection(call: ast.Call) -> bool:
    """Whether this call makes a GDBus connection of the program's own."""
    return _name(call) in _GDBUS_CONNECTIONS and not (_name(call) in ("new_sync", "new") and not (
        isinstance(call.func, ast.Attribute) and _name_of(call.func.value).endswith("DBusConnection")))


def _registers_itself_through_gdbus(call: ast.Call, flag_names: frozenset[str]) -> bool:
    """Whether this call makes a GDBus connection of the program's own with `MESSAGE_BUS_CONNECTION`, the flag
    written in its flags or under a name (`flag_names`) the program binds to an expression that holds it."""
    if not _gdbus_connection(call):
        return False
    flags = _argument(call, _GDBUS_CONNECTIONS[_name(call)], "flags")
    return flags is not None and any(
        _name_of(each) == "MESSAGE_BUS_CONNECTION" or (isinstance(each, ast.Name) and each.id in flag_names)
        for each in ast.walk(flags))


def _name_of(node: ast.AST) -> str:
    return node.attr if isinstance(node, ast.Attribute) else getattr(node, "id", "")


def _flag_names(tree: ast.AST) -> frozenset[str]:
    """The names a program binds to an expression that holds `MESSAGE_BUS_CONNECTION`."""
    return frozenset(target.id for node in ast.walk(tree) if isinstance(node, ast.Assign)
                     and any(_name_of(each) == "MESSAGE_BUS_CONNECTION" for each in ast.walk(node.value))
                     for target in node.targets if isinstance(target, ast.Name))


def _bus_constructor(call: ast.Call) -> bool:
    return _name(call) in _BUS_CONSTRUCTORS or (
        _name(call) == "Bus" and isinstance(call.func, ast.Attribute) and getattr(call.func.value, "id", "") == "dbus")


def _bus_names(tree: ast.AST) -> frozenset[str]:
    """The names and attributes a program binds to a dbus-python bus connection (`bus = dbus.SystemBus()`,
    `self.session = dbus.bus.BusConnection(address)`)."""
    return frozenset(_name_of(target) for node in ast.walk(tree)
                     if isinstance(node, (ast.Assign, ast.AnnAssign)) and isinstance(node.value, ast.Call)
                     and _bus_constructor(node.value)
                     for target in (node.targets if isinstance(node, ast.Assign) else [node.target]))


def _on_a_bus(call: ast.Call, bus_names: frozenset[str]) -> bool:
    """Whether a method is called on a dbus-python bus connection: one made in the call, a name or attribute the
    program binds to one (`bus_names`), or one whose own name says it is a bus (`bus`, `self.bus`, `system_bus`)."""
    if not isinstance(call.func, ast.Attribute):
        return False
    target = call.func.value
    if isinstance(target, ast.Call):
        return _bus_constructor(target)
    name = _name_of(target)
    return name in bus_names or "bus" in name.lower().split("_")


def _default_limit(call: ast.Call, texts: Mapping[str, str], bus: bool,
                   flag_names: frozenset[str] = frozenset(), bus_names: frozenset[str] = frozenset()) -> str | None:
    """What leaves this call to a library's default limit, if anything. `bus`: the program makes a dbus-python bus
    connection, on which a proxy or a receiver of a well-known name asks the name's owner. `flag_names`: the names
    the program binds to GDBus flags that make a connection register by GDBus's own Hello. `bus_names`: the names
    and attributes it binds to a bus connection, on which a bus helper asks the bus daemon."""
    name = _name(call)
    if _registers_itself_through_gdbus(call, flag_names):
        return f"{name}(...) registers by GDBus's own Hello under its 25-second default"
    if _bus_constructor(call):
        return f"{name}(...) says Hello under libdbus's 25-second default"
    if name in _BUS_HELPERS and _on_a_bus(call, bus_names):
        return f"{name}(...) asks the bus daemon under libdbus's 25-second default"
    if bus and ((name == "get_object" and _well_known(_argument(call, 0, "bus_name", "named_service"), texts))
                or (name == "add_signal_receiver"
                    and _well_known(_argument(call, 3, "bus_name", "named_service"), texts))):
        return f"{name}(...) asks a well-known name's owner under libdbus's 25-second default"
    if name in _LIMITED_CALLS and _argument(call, *_LIMITED_CALLS[name]) is None:
        return f"{name}(...) names no limit: libdbus's 25-second default"
    if name == "call_sync":
        limit = _argument(call, 7 if len(call.args) > 7 else 3 if len(call.args) > 3 else None, "timeout_msec")
        if limit is not None and _number(limit, {}) == -1:
            return f"{name}(...) leaves its limit to GDBus's 25-second default"
    return None


def _plain_names(tree: ast.AST) -> tuple[frozenset[str], frozenset[str]]:
    """The names a program binds to dbus-python's plain connection class (`from dbus.connection import Connection`,
    also renamed) and to its module (`import dbus.connection as plain`, `from dbus import connection as dc`)."""
    classes: set[str] = set()
    modules: set[str] = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.ImportFrom) and node.module == "dbus.connection":
            classes.update(alias.asname or alias.name for alias in node.names if alias.name == "Connection")
        elif isinstance(node, ast.ImportFrom) and node.module == "dbus":
            modules.update(alias.asname or alias.name for alias in node.names if alias.name == "connection")
        elif isinstance(node, ast.Import):
            modules.update(alias.asname for alias in node.names if alias.name == "dbus.connection" and alias.asname)
    return frozenset(classes), frozenset(modules)


def _plain_connection(call: ast.Call, classes: frozenset[str] = frozenset(),
                      modules: frozenset[str] = frozenset()) -> bool:
    """dbus-python's plain connection, `dbus.connection.Connection(...)`, which asks the bus nothing on its own: also
    made through a name the program binds to its class or its module (`_plain_names`)."""
    if isinstance(call.func, ast.Name):
        return call.func.id in classes
    return (_name(call) == "Connection" and isinstance(call.func, ast.Attribute)
            and (_name_of(call.func.value) == "connection" or _dotted(call.func.value) in modules))


def _dotted(node: ast.AST) -> str | None:
    """A name or attribute chain as written (`match`, `self.match`), whatever its context."""
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        base = _dotted(node.value)
        return None if base is None else base + "." + node.attr
    return None


def _receives_itself(call: ast.Call, parents: Mapping[int, ast.AST], texts: Mapping[str, str]) -> bool:
    """Whether a receiver on a plain connection is served by its own function: the function keeps the receiver
    under a name, sends its rule by AddMatch (a call naming "AddMatch" and given `str(<name>)`), and, for a
    well-known sender written there, sets the sender's owner on it (`<name>.set_sender_name_owner(...)`)."""
    statement = parents.get(id(call))
    if not (isinstance(statement, ast.Assign) and len(statement.targets) == 1 and statement.value is call):
        return False
    kept = _dotted(statement.targets[0])
    scope: ast.AST = statement
    while id(scope) in parents and not isinstance(scope, (ast.FunctionDef, ast.AsyncFunctionDef)):
        scope = parents[id(scope)]
    calls = [node for node in ast.walk(scope) if isinstance(node, ast.Call)]
    sent = kept is not None and any(
        any(isinstance(argument, ast.Constant) and argument.value == "AddMatch" for argument in each.args)
        and any(isinstance(inner, ast.Call) and _name(inner) == "str" and len(inner.args) == 1
                and _dotted(inner.args[0]) == kept
                for argument in (*each.args, *(keyword.value for keyword in each.keywords))
                for inner in ast.walk(argument))
        for each in calls)
    followed = not _well_known(_argument(call, 3, "bus_name", "named_service"), texts) or any(
        _name(each) == "set_sender_name_owner" and isinstance(each.func, ast.Attribute)
        and _dotted(each.func.value) == kept for each in calls)
    return sent and followed


def _registered_by_itself(call: ast.Call, flag_names: frozenset[str]) -> bool:
    """Whether this call opens a connection the program registers by a Hello of its own: an own GDBus connection
    without `MESSAGE_BUS_CONNECTION`, or `guest_bus.registered_connection`, which a program sent as text carries."""
    return _name(call) == "registered_connection" or (
        _gdbus_connection(call) and not _registers_itself_through_gdbus(call, flag_names))


def _tracked(source: str, *, first_line: int, depth: int, skip_image: bool) -> set[tuple[int, str, str]]:
    """Every call of one program left to a library's default limit (`DEFAULT_LIMIT_RULE`), and every signal
    subscription its connection does not serve (`SUBSCRIPTION_RULE`): a GDBus `signal_subscribe` beside a
    connection the program registers by its own Hello, and a receiver on a plain dbus-python connection whose
    function does not send its match or follow its sender (`_receives_itself`). The same of the programs its
    strings carry, as (line, what, rule); not in the text that builds a guest image (`_sites`)."""
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", SyntaxWarning)
        tree = ast.parse(source)
    image = image_functions(tree) if skip_image else set()
    texts = _texts(tree)
    bus = any(isinstance(node, ast.Call) and _bus_constructor(node) for node in ast.walk(tree))
    flag_names = _flag_names(tree)
    bus_names = _bus_names(tree)
    own = any(isinstance(node, ast.Call) and _registered_by_itself(node, flag_names) for node in ast.walk(tree))
    plain_classes, plain_modules = _plain_names(tree)
    plain = any(isinstance(node, ast.Call) and _plain_connection(node, plain_classes, plain_modules)
                for node in ast.walk(tree))
    parents = {id(child): node for node in ast.walk(tree) for child in ast.iter_child_nodes(node)}
    documentation = {id(node.value) for node in ast.walk(tree)
                     if isinstance(node, ast.Expr) and isinstance(node.value, ast.Constant)}
    found: set[tuple[int, str, str]] = set()

    def visit(node: ast.AST, prefix: str) -> None:
        for child in ast.iter_child_nodes(node):
            if isinstance(child, ast.ClassDef):
                visit(child, prefix + child.name + ".")
                continue
            if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)):
                if prefix + child.name not in image:
                    visit(child, prefix + child.name + ".")
                continue
            line = first_line + getattr(child, "lineno", 1) - 1
            what = _default_limit(child, texts, bus, flag_names, bus_names) if isinstance(child, ast.Call) else None
            if what is not None:
                found.add((line, what, DEFAULT_LIMIT_RULE))
            if own and isinstance(child, ast.Call) and _name(child) == "signal_subscribe":
                found.add((line, "signal_subscribe(...) beside a connection registered by its own Hello, which GDBus "
                                 "gives no match rule and no sender", SUBSCRIPTION_RULE))
            if (plain and isinstance(child, ast.Call) and _name(child) == "add_signal_receiver"
                    and not _receives_itself(child, parents, texts)):
                found.add((line, "add_signal_receiver(...) on a plain connection, which sends the bus no AddMatch for "
                                 "it and follows no well-known sender's owner", SUBSCRIPTION_RULE))
            if (depth < _DEPTH and isinstance(child, ast.Constant) and isinstance(child.value, str)
                    and id(child) not in documentation and "(" in child.value):
                try:
                    found.update(_tracked(child.value, first_line=line, depth=depth + 1, skip_image=False))
                except (SyntaxError, ValueError):
                    pass
            visit(child, prefix)

    visit(tree, "")
    return found


def python_findings(path: str, source: str) -> list[tuple[str, str]]:
    """Every written wait limit in one source (`RULE`), every D-Bus call it leaves to a library's default limit
    (`DEFAULT_LIMIT_RULE`), and every signal subscription its connection does not serve (`SUBSCRIPTION_RULE`): a
    GDBus subscription beside a connection it registers by its own Hello, and a receiver on a plain dbus-python
    connection whose function does not send its match or follow its sender; as (finding, rule)."""
    lines = source.splitlines()
    sites = {(line, what, RULE) for line, what in _sites(source, first_line=1, depth=0, skip_image=True)}
    sites |= _tracked(source, first_line=1, depth=0, skip_image=True)
    return [(f"{path}:{line}: {lines[line - 1].strip() if 0 < line <= len(lines) else what} ({what})", rule)
            for line, what, rule in sorted(sites)]


_DRIVER = TreeCheckRule(
    scanned, analyze=python_findings, unreadable="its waits cannot be checked",
    parse_errors=(SyntaxError, ValueError), parallel=True, namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

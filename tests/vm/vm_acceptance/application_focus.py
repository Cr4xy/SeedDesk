from .application_operations import ApplicationObserver
from .causal_wait import ConditionExpired, await_condition
from .interactive import (_navigation_click, _point_confirmation, _position_control, _withdraw_pointer,
                          semantic_ui_inventory)
from .keyboard import await_routed_input_answered, held_key, press_key
from .operation import operation_scope
from .scheduling import ENSURE_REPEAT_PRESS_SECONDS
from .semantic_operations import ChangedProvider, Navigator, Selector


def focus_owned_window(guest, instance, *, deadline, through=None, await_focus=True):
    """Focus instance via the window switcher; through names the parent whose row reaches a window
    standing in its place (such as a file dialog). With await_focus=False, returns after one click
    so the caller can retry withheld clicks.
    """
    row = instance if through is None else through
    if through is not None and through.session != instance.session:
        raise ChangedProvider('the window reached through another belongs to another desktop session')
    with operation_scope(deadline, guest=guest) as bound:
        # The sidebar deliberately keeps hovered rows still. Take the pointer
        # to the shared neutral point before waiting for a new mount lease's
        # row, including when this client already holds the keyboard.
        _withdraw_pointer(guest)
        observer = ApplicationObserver(guest)

        def holds_keyboard():
            current = observer.refresh(instance, bound)
            if current is None:
                raise ChangedProvider('the retained client ended before focus completed')
            return current.focused

        if not await_routed_input_answered(guest, bound.remaining):
            raise RuntimeError('the desktop did not answer the input preceding transfer focus')
        if holds_keyboard():
            return

        def shell_inventory(read_deadline):
            def complete_shell():
                holds_keyboard()  # Revalidate the exact retained launch/window on every read.
                value = semantic_ui_inventory(guest, within_seconds=read_deadline.remaining)
                if value.get('session_id') != instance.session:
                    raise ChangedProvider('the window switcher belongs to another desktop session')
                sources = [source for source in value.get('sources', ())
                           if source.get('application_id') == 'seeddesk-desktop'
                           and source.get('window') is None]
                if len(sources) > 1:
                    raise RuntimeError('the window switcher has duplicate shell providers')
                if value.get('sources_complete') is True and sources and sources[0].get('status') == 'complete':
                    return value
                return None

            return await_condition(complete_shell, lambda value: value is not None,
                                   boundary='the complete session-scoped window switcher',
                                   seconds=read_deadline.remaining,
                                   clock=read_deadline.clock.monotonic, sleep=read_deadline.clock.sleep)

        # Complete Alt+Tab chords only toggle the front two windows; use the standing switcher's
        # canonical window ID instead to target any window regardless of stack order or duplicate
        # titles.
        navigator = Navigator(shell_inventory, observation=instance.observation)
        target = Selector('seeddesk-desktop', 'list_item', '',
                          ancestor=('panel', 'Window switcher'),
                          observation=instance.observation, session=instance.session,
                          control_id=f'switcher-window-{row.window}')

        def choose_row():
            with held_key(guest, 'alt'):
                press_key(guest, 'tab')
                # The press ends with the pointer withdrawn to the shared
                # neutral point, so no walk leaves it resting on whatever
                # stands under the closed switcher.
                navigator.press(target, bound,
                                position=lambda node: _position_control(guest, node),
                                confirm=lambda node: _point_confirmation(guest, target.application, node, bound,
                                                                         inventory=navigator.latest),
                                withdraw=lambda: _withdraw_pointer(guest),
                                inject=lambda: _navigation_click(guest, 'left', bound))

        def switcher_standing():
            value = shell_inventory(bound)
            return any(node.get('role') == 'panel' and node.get('label') == 'Window switcher'
                       for source in value.get('sources', ()) for node in source.get('nodes', ()))

        choose_row()
        if not await_focus:
            return
        # The desktop withholds clicks on rows that just moved; retry selecting the row after
        # ENSURE_REPEAT_PRESS_SECONDS while the window lacks focus and no switcher is open, until
        # the deadline expires.
        while True:
            try:
                await_condition(holds_keyboard, bool, boundary='the retained client holding the keyboard',
                                seconds=min(bound.remaining, ENSURE_REPEAT_PRESS_SECONDS),
                                clock=bound.clock.monotonic, sleep=bound.clock.sleep)
                return
            except ConditionExpired:
                bound.check('the retained client holding the keyboard')
            if not switcher_standing():
                choose_row()


def await_keyboard_on_arrival(guest, instance, *, deadline):
    """Wait for a desktop-initiated launch (menu, Meta+Q, Meta+A) to receive focus via
    handle_window_arrival (crates/seeddesk-desktop/src/desktop/migration.rs), which may happen
    shortly after mapping; observe without injecting focus input.
    """
    observer = ApplicationObserver(guest)
    with operation_scope(deadline, guest=guest) as bound:
        return await_condition(
            lambda: observer.refresh(instance, bound),
            lambda current: current is not None and current.focused,
            boundary='the desktop handing its own launch the keyboard',
            seconds=bound.remaining, interval=0.1, clock=bound.clock.monotonic, sleep=bound.clock.sleep)

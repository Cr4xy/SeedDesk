"""Covers three installed Settings / NetworkManager checks: local dummy IP installation, synthetic
stored-secret retention, and subject-account authorization refusal with retained drafts.
"""
from dataclasses import replace

from .network_configuration_fixtures import NetworkProfile
from .network_fixture_view import network_child_in_scope
from .operation_executor import Press, ScenarioContext
from .ui_outcomes import ControlFlags, ControlIntent, ControlPresent, FieldValue


def network_configuration_phase(context: ScenarioContext) -> None:
    context.fixtures.prepare(deadline=context.deadline(180))
    window = context.fixtures.launch_settings(deadline=context.deadline(120))

    def control(role, label, identity=None):
        return context.observations.resolve_control(
            replace(window.instance.selector(role, label), control_id=identity),
            deadline=context.deadline(90))

    # The sidebar shows only the pages its height holds, and Network can lie
    # below them: the renderer publishes no row out of view. Settings' own
    # search lists the page first, in view, wherever the sidebar puts it.
    search = control("text-field", "", "settings-search")
    context.ui.replace_text(search, "Network", deadline=context.deadline(90))
    network = control("search_result", "Network")
    page = ControlIntent(window, "button", "Profiles and settings")
    context.ui.perform(Press(network), ControlPresent(page), deadline=context.deadline(90))
    opener = control("button", "Profiles and settings")
    closed = ControlIntent(window, "button", "Back to connections")
    context.ui.perform(Press(opener), ControlPresent(closed), deadline=context.deadline(120))

    def profile_control(profile, name):
        return context.fixtures.profile_control(profile, name, deadline=context.deadline(180))

    def edit(profile, name, value):
        context.ui.replace_text(profile_control(profile, name), value, deadline=context.deadline(120))

    def add(profile, family, name):
        button = profile_control(profile, family + ".add-" + name)
        # Require the new field's exact identity in the observed sheet scope;
        # absence alone authorizes neither another Add nor an edit.
        suffix = "field." + family + (".address.0" if name == "address" else ".route.0.destination")
        prefix = button.selector.control_id.removesuffix(family + ".add-" + name)
        appeared = network_child_in_scope(button, "text-field", prefix + suffix)
        context.ui.perform(Press(button), ControlPresent(appeared), deadline=context.deadline(120))

    dummy = NetworkProfile.DUMMY
    context.fixtures.select_profile(dummy, deadline=context.deadline(180))
    before = context.fixtures.baseline(dummy, deadline=context.deadline(90))
    edit(dummy, "field.ipv4.address.0", "192.0.2.10/24")
    add(dummy, "ipv4", "route")
    edit(dummy, "field.ipv4.route.0.destination", "198.51.100.0/24")
    edit(dummy, "field.ipv4.route.0.next-hop", "192.0.2.1")
    edit(dummy, "field.ipv4.route.0.metric", "77")
    manual = profile_control(dummy, "field.ipv6.method=manual")
    context.ui.perform(Press(manual), ControlFlags(manual, selected=True), deadline=context.deadline(120))
    add(dummy, "ipv6", "address")
    edit(dummy, "field.ipv6.address.0", "2001:db8:353::10/64")
    add(dummy, "ipv6", "route")
    edit(dummy, "field.ipv6.route.0.destination", "2001:db8:354::/64")
    edit(dummy, "field.ipv6.route.0.next-hop", "2001:db8:353::1")
    edit(dummy, "field.ipv6.route.0.metric", "88")
    saved = context.fixtures.saved_outcome(before, deadline=context.deadline(30))
    context.ui.perform(Press(profile_control(dummy, "save")), saved, deadline=context.deadline(180))
    installed = context.fixtures.installed_outcome(before, deadline=context.deadline(30))
    context.ui.perform(Press(profile_control(dummy, "reconnect")), installed, deadline=context.deadline(240))
    context.fixtures.await_installed(before, deadline=context.deadline(120))

    credential = NetworkProfile.CREDENTIAL
    context.fixtures.select_profile(credential, deadline=context.deadline(180))
    secret_before = context.fixtures.baseline(credential, deadline=context.deadline(90))
    edit(credential, "field.ipv4.address.0", "192.0.2.22/24")
    retained = context.fixtures.saved_outcome(secret_before, deadline=context.deadline(30))
    credential_save = profile_control(credential, "save")
    context.ui.perform(Press(credential_save), retained, deadline=context.deadline(180))
    context.fixtures.await_saved_presentation(credential, "192.0.2.22/24", deadline=context.deadline(120))
    # An unsaved distinct value makes the later Reload's completion observable.
    # Enter it before GetSecrets advances the daemon's profile version, and
    # keep the persisted .22 settings unchanged throughout the secret probe.
    edit(credential, "field.ipv4.address.0", "192.0.2.55/24")
    context.fixtures.focus_reload(credential, deadline=context.deadline(180))
    context.fixtures.assert_secret_retained(secret_before, deadline=context.deadline(120))

    restored = context.fixtures.reload_profile(credential, "192.0.2.22/24", deadline=context.deadline(180))
    context.observations.wait(FieldValue(restored, "192.0.2.22/24"), deadline=context.deadline(90))
    context.fixtures.refuse_modification(window, deadline=context.deadline(120))
    denied_before = context.fixtures.baseline(credential, deadline=context.deadline(90))
    draft = "192.0.2.99/24"
    edit(credential, "field.ipv4.address.0", draft)
    save = profile_control(credential, "save")
    # The real wrapped footer publishes the sticky controller result where a
    # person can see it after Save. A transient disabled/Pending state would
    # not prove refusal and is deliberately not an outcome here.
    refused = context.fixtures.refused_outcome(denied_before, deadline=context.deadline(30))
    context.ui.perform(Press(save), refused, deadline=context.deadline(180))
    context.observations.wait(FieldValue(profile_control(credential, "field.ipv4.address.0"), draft),
                              deadline=context.deadline(90))
    # Reveal through actual non-editor keyboard focus and Home. Neither
    # remembered field text nor the unchanged daemon alone proves UI retention.
    dirty = context.fixtures.reveal_dirty(credential, deadline=context.deadline(180))
    context.observations.wait(ControlPresent(dirty), deadline=context.deadline(90))
    context.fixtures.assert_refused(denied_before, deadline=context.deadline(120))

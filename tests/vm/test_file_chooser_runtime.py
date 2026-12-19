#!/usr/bin/env python3

from __future__ import annotations

import inspect
from pathlib import Path
import unittest

import vm_test
from test_apps_commons import apps_commons_dependents
from vm_acceptance.ubuntu_guest import UBUNTU_24_04
from vm_acceptance import desktop_services_experiments
from vm_acceptance import file_chooser_portal


ROOT = Path(__file__).resolve().parents[2]
CONTROLLER_PREFLIGHT = ROOT / "src/bin/seeddeskctl/preflight.rs"
CONTROLLER_PREFLIGHT_HOST = ROOT / "src/bin/seeddeskctl/preflight/host.rs"
ACCOUNT_LAUNCH = ROOT / "scripts/run.sh"
DESKTOP_MANIFEST = ROOT / "crates/seeddesk-desktop/Cargo.toml"
DESKTOP_CONSTANTS = ROOT / "crates/seeddesk-desktop/src/desktop/constants.rs"
DESKTOP_CHOOSER = ROOT / "crates/seeddesk-desktop/src/desktop/file_chooser.rs"
DESKTOP_SCENE = ROOT / "crates/seeddesk-desktop/src/desktop/scene.rs"
APP_CHOOSER_SERVICE = ROOT / "apps/file-explorer/src/portal_chooser.rs"
APP_CHOOSER_WINDOW = ROOT / "apps/file-explorer/src/chooser_window.rs"
SESSION_BUS_HOLDER = ROOT / "crates/seeddesk-private-bus/src/lib.rs"
DOCUMENT_SERVICES = ROOT / "crates/seeddesk-private-bus/src/document_services.rs"

NOBLE_ARTIFACTS = {
    "xdg-desktop-portal": (
        "/usr/libexec/xdg-document-portal",
        "/usr/libexec/xdg-permission-store",
        "/usr/share/dbus-1/services/org.freedesktop.portal.Documents.service",
        "/usr/share/dbus-1/services/org.freedesktop.impl.portal.PermissionStore.service",
    ),
}


class FileChooserRuntimeContract(unittest.TestCase):
    def test_document_services_are_direct_guest_inputs(self) -> None:
        self.assertEqual(UBUNTU_24_04.file_chooser_packages, tuple(NOBLE_ARTIFACTS))
        self.assertEqual(UBUNTU_24_04.file_chooser_artifacts, NOBLE_ARTIFACTS)
        for package in NOBLE_ARTIFACTS:
            with self.subTest(package=package):
                self.assertEqual(UBUNTU_24_04.guest_packages.count(package), 1)

    def test_preflight_and_launch_require_the_complete_document_contract(self) -> None:
        preflight = CONTROLLER_PREFLIGHT.read_text(encoding="utf-8")
        host = CONTROLLER_PREFLIGHT_HOST.read_text(encoding="utf-8")
        launch = ACCOUNT_LAUNCH.read_text(encoding="utf-8")
        self.assertIn("verify_portal_file_chooser_contract()", preflight)
        self.assertIn(
            '"$LAUNCH_CONTROLLER" preflight "$PREFLIGHT_MODE" --project-root "$ROOT"',
            launch,
        )
        # Executable selection, including the exact Ubuntu preference, is
        # exercised over directory fixtures in system_executables_tests.rs.
        # The remaining package inputs are fixed D-Bus activation files.
        for path in NOBLE_ARTIFACTS["xdg-desktop-portal"][2:]:
            with self.subTest(path=path):
                self.assertIn(path, host)

    def test_desktop_keeps_app_only_chooser_code_out_of_its_graph(self) -> None:
        desktop = DESKTOP_MANIFEST.read_text(encoding="utf-8")
        self.assertNotIn("seeddesk-app-commons", desktop)
        self.assertNotIn("crates/apps/", desktop)
        self.assertEqual(apps_commons_dependents(ROOT), set())
        self.assertIn("seeddesk-ui", desktop)

    def test_the_desktop_draws_no_file_chooser_of_its_own(self) -> None:
        """Desktop crates built in the complete gate cannot reach `crates/apps/`, so the chooser
        launches File Explorer instead of drawing a panel in the desktop scene.
        """
        chooser = DESKTOP_CHOOSER.read_text(encoding="utf-8")
        scene = DESKTOP_SCENE.read_text(encoding="utf-8")
        for gone in (
            "push_portal_file_chooser",
            "portal_file_chooser_layout",
            "portal_file_chooser_claims_pointer",
            "portal_file_chooser_claims_keyboard",
            # The question is not registered against the window that asked, so
            # that window going away no longer takes it with it. Only the print
            # dialog is still drawn over its parent.
            "portal_file_chooser_parent_is_live",
        ):
            with self.subTest(gone=gone):
                self.assertNotIn(gone, chooser)
                self.assertNotIn(gone, scene)
        self.assertIn("launch_application_from_service(", chooser)

    def test_the_launch_ticket_is_one_contract_on_both_sides(self) -> None:
        """Desktop and app live in separate Cargo workspaces and cannot share a type, so this test
        pins the exact request-ticket strings minted by the desktop for the launched window.
        """
        desktop = DESKTOP_CONSTANTS.read_text(encoding="utf-8")
        app = APP_CHOOSER_SERVICE.read_text(encoding="utf-8")
        for shared in (
            '"SEEDDESK_DESKTOP_REQUEST"',
            '"file-chooser:"',
            '"file_chooser"',
        ):
            with self.subTest(shared=shared):
                self.assertIn(shared, desktop)
                self.assertIn(shared, app)
        # The ticket reaches exactly one process, through the registry slot the
        # generation declares for a launch it made to answer its own request.
        self.assertIn("DESKTOP_REQUEST_PARAMETER", desktop)
        self.assertIn(
            "OptionalLaunchParameter",
            (ROOT / "crates/seeddesk-desktop/src/desktop/manifest.rs").read_text(
                encoding="utf-8"
            ),
        )
        window = APP_CHOOSER_WINDOW.read_text(encoding="utf-8")
        self.assertIn("portal_chooser::claim(ticket)", window)
        self.assertIn("fill_the_window()", window)

    def test_document_helpers_are_authenticated_before_an_application_starts(self) -> None:
        holder = SESSION_BUS_HOLDER.read_text(encoding="utf-8")
        services = DOCUMENT_SERVICES.read_text(encoding="utf-8")
        self.assertLess(
            holder.index("document_services::preactivate("),
            holder.index("launched.spawn()"),
        )
        self.assertIn("libc::setsid()", holder)
        for evidence in (
            "StartServiceByName",
            "GetNameOwner",
            "GetConnectionUnixProcessID",
            "/proc/{pid}/exe",
            "actual.dev(), actual.ino()",
            "process_group",
            "session",
        ):
            with self.subTest(evidence=evidence):
                self.assertIn(evidence, services)
        self.assertIn("message.destination = Some(connection.destination.clone())", (
            ROOT / "crates/seeddesk-portal-service/src/portal_documents.rs"
        ).read_text(encoding="utf-8"))

    def test_focused_vm_keeps_the_document_mount_and_real_x11_parent(self) -> None:
        public = inspect.getsource(file_chooser_portal.verify_application_file_chooser_portal)
        for boundary in (
            "org.freedesktop.portal.Documents",
            "GetMountPoint",
            "/run/flatpak/doc",
            "probe_visible",
            "sandbox_paths",
            "--parent-window",
            "xev -name SeedDeskPortalParentmodal",
            "application_mapped",
            "application_process_exited",
            "keyboard_focus_changed",
        ):
            with self.subTest(boundary=boundary):
                self.assertIn(boundary, public)
        experiments = inspect.getsource(
            desktop_services_experiments.bind_desktop_services_experiments
        )
        self.assertIn("verify_application_file_chooser_portal", experiments)

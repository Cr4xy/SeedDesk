"""The gallery diagnostic's image, comparison and baseline fixture contract."""
import importlib.util
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import subprocess
import shlex
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import app_location
import atomic_file
from pool_host_stand_in import fixture_run  # noqa: E402
spec = importlib.util.spec_from_file_location("style_gallery", ROOT / "scripts/style_gallery.py")
gallery = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = gallery
spec.loader.exec_module(gallery)


PIXEL = gallery.Image(1, 1, bytes([1, 2, 3, 255]))


def write_dummy_apps(root, names):
    for name in names:
        directory = root / "apps" / name
        directory.mkdir(parents=True)
        atomic_file.write_text(directory / "Cargo.toml", "")
        atomic_file.write_text(directory / "seeddesk-app.toml", "")


def make_repository(root, name, apps):
    checkout = root / "clones" / name
    for identifier, (fixture, noninteractive) in apps.items():
        (checkout / identifier / "src").mkdir(parents=True)
        atomic_file.write_text(checkout / identifier / "seeddesk-app.toml", f"noninteractive = {str(noninteractive).lower()}\n")
        atomic_file.write_text(checkout / identifier / "src" / "main.rs", "fn style_gallery_main_window() {}\n" if fixture else "fn main() {}\n")
    return {"name": name, "checkout": str(checkout)}


def write_repository_listing(root, repositories, filename="host-input.json"):
    (root / "checkout").mkdir()
    listing = root / filename
    atomic_file.write_text(listing, json.dumps({"schema": 1, "repositories": repositories}))
    return listing


class _GalleryTestCase(unittest.TestCase):
    def temp_dir(self) -> Path:
        return Path(self.enterContext(tempfile.TemporaryDirectory()))


class StyleGallery(_GalleryTestCase):
    def test_png_round_trip_preserves_transparency_and_exact_pixels(self):
        path = self.temp_dir() / "frame.png"
        image = gallery.Image(2, 2, bytes([255, 32, 0, 128, 0, 0, 0, 0, 14, 29, 100, 255, 0, 255, 0, 255]))
        image.write(path)
        self.assertEqual(gallery.Image.read(path), image)
        corrupt = bytearray(path.read_bytes())
        corrupt[24] ^= 1
        atomic_file.write_bytes(path, corrupt)
        with self.assertRaisesRegex(ValueError, "chunk"):
            gallery.Image.read(path)

    def test_diff_counts_pixels_not_channels_and_includes_size_changes(self):
        before = gallery.Image(2, 1, bytes([1, 2, 3, 255, 4, 5, 6, 255]))
        after = gallery.Image(2, 1, bytes([1, 2, 3, 255, 7, 8, 9, 255]))
        self.assertEqual(gallery.difference(before, before)[0], 0)
        self.assertEqual(gallery.difference(before, after)[0], 1)
        smaller = gallery.Image(1, 1, before.pixels[:4])
        count, image = gallery.difference(before, smaller)
        self.assertEqual(count, 1)
        self.assertEqual((image.width, image.height), (2, 1))
        with self.assertRaisesRegex(ValueError, "pixel bound"):
            gallery.difference(gallery.Image(gallery.PIXEL_LIMIT, 1, b""), gallery.Image(1, gallery.PIXEL_LIMIT, b""))

    def test_comparison_records_missing_and_identical_surfaces(self):
        root = self.temp_dir()
        before, after = root / "before", root / "after"
        (before / "shell").mkdir(parents=True)
        (after / "shell").mkdir(parents=True)
        PIXEL.write(before / "shell" / "same.png")
        PIXEL.write(after / "shell" / "same.png")
        PIXEL.write(before / "shell" / "removed.png")
        PIXEL.write(after / "shell" / "added.png")
        gallery.compare(before, after, root, ["shell"])
        rows = json.loads((root / "comparison.json").read_text())
        self.assertEqual({r["surface"]: r["status"] for r in rows}, {"same.png": "identical", "removed.png": "removed", "added.png": "added"})
        self.assertEqual(rows[-1]["changed_pixels"], 0)
        self.assertEqual(rows[0]["changed_pixels"], 1)
        self.assertEqual(rows[1]["changed_pixels"], 1)
        self.assertNotIn("box", rows[-1])
        for row in rows[:2]:
            self.assertEqual(row["box"], dict(x=0, y=0, width=1, height=1))
            self.assertEqual(set(row["crops"]), {"before", "after"})
        self.assertTrue((root / "shell-difference.png").is_file())
        self.assertFalse(list(root.glob(".comparison-parts-*")))

    def test_unknown_theme_is_refused_before_a_checkout_or_run(self):
        self.assertEqual(gallery.select_theme("Original"), "original")
        self.assertEqual(gallery.select_theme("probe"), "probe")
        for refused in ["../other", "original/../../x", "", "-dash", "nothing-shipped"]:
            with self.assertRaisesRegex(ValueError, "Unknown theme"):
                gallery.select_theme(refused)
        root = self.temp_dir()
        (root / gallery.THEMES).mkdir(parents=True)
        atomic_file.write_text(root / gallery.THEMES / "paper.json", "{}\n")
        self.assertEqual(gallery.select_theme("paper", root), "paper")
        with self.assertRaisesRegex(ValueError, "paper, probe"):
            gallery.select_theme("ink", root)

    def test_a_theme_showing_a_screen_effect_is_chosen_by_the_effects_the_checkout_has(self):
        root = self.temp_dir()
        (root / gallery.THEMES).mkdir(parents=True)
        with self.assertRaisesRegex(ValueError, "Unknown theme"):
            gallery.select_theme("effect-scanlines", root)
        (root / gallery.EFFECTS).mkdir(parents=True)
        for effect in ["scanlines", "vignette"]:
            atomic_file.write_text(root / gallery.EFFECTS / f"{effect}.glsl", "\n")
        self.assertEqual(gallery.effect_themes(root), ["effect-scanlines", "effect-vignette", "effect-layers"])
        self.assertEqual(gallery.select_theme("Effect-Scanlines", root), "effect-scanlines")
        self.assertEqual(gallery.select_theme("effect-layers", root), "effect-layers")
        with self.assertRaisesRegex(ValueError, "probe, effect-scanlines, effect-vignette, effect-layers"):
            gallery.select_theme("effect-plasma", root)
        self.assertIn("effect-crt", gallery.effect_themes())

    def test_every_picture_directory_names_the_theme_its_pictures_are_drawn_under(self):
        root = self.temp_dir()
        runs = []

        def command(_root, args, environment=None, step=None):
            directory = Path(environment["SEEDDESK_APP_FRAME_DIR"])
            runs.append((directory / gallery.SELECTION).read_text())
            self.assertFalse((directory / gallery.DRAFT).exists(), "a shipped theme needs no draft beside it")
            self.assertFalse((directory / gallery.PROFILES).exists(), "every profile is drawn")
            PIXEL.write(directory / "frame.png")

        with patch.object(gallery, "command", side_effect=command):
            gallery.render(root, root / "out", ["mutator"], gallery.Choice("probe", "Probe"))
        self.assertEqual(runs, ["probe\n"])

    def test_an_area_that_fails_is_named_and_the_next_area_is_still_drawn(self):
        root = self.temp_dir()

        def command(_root, args, environment=None, step=None):
            directory = Path(environment["SEEDDESK_APP_FRAME_DIR"])
            PIXEL.write(directory / "kept-before-the-failure.png")
            if "seeddesk-desktop" in args:
                raise subprocess.CalledProcessError(101, args, output="test result: FAILED. 1 passed; 1 failed\n")

        failed = []
        with patch.object(gallery, "command", side_effect=command):
            gallery.render(root, root / "out", ["shell", "mutator"], gallery.Choice("paper", "Paper"), failed)
            self.assertEqual(len(failed), 1)
            self.assertTrue(failed[0].startswith("shell: "), failed)
            self.assertTrue((root / "out" / "shell-contact.png").is_file(), "the pictures kept before the failure stay")
            self.assertTrue((root / "out" / "mutator-contact.png").is_file(), "the next area is drawn")
            with self.assertRaises(subprocess.CalledProcessError):
                gallery.render(root, root / "baseline", ["shell", "mutator"], gallery.Choice("original", "Original"))
            self.assertFalse((root / "baseline" / "mutator").exists(), "a baseline stops at its first failure")

    def test_a_probe_gallery_names_every_surface_still_drawing_an_original_only_colour(self):
        known = gallery.original_colours()
        word = next(iter(known))
        red, green, blue = word & 255, word >> 8 & 255, word >> 16 & 255
        probe_only = bytes([1, 2, 3, 255])
        while int.from_bytes(probe_only, "little") in known:
            probe_only = bytes([probe_only[0] + 1, 2, 3, 255])
        output = self.temp_dir()
        (output / "apps" / "paint").mkdir(parents=True)
        stale = bytes([red, green, blue, 255])
        gallery.Image(8, 4, stale * 24 + probe_only * 8).write(output / "apps" / "paint" / "window.png")
        # A few stray pixels are a blend of two probe colours, not a surface.
        gallery.Image(8, 4, stale * 3 + probe_only * 29).write(output / "apps" / "paint" / "edge.png")
        found = gallery.check_original_colours(output, ["apps"])
        self.assertEqual([(row["surface"], row["pixels"]) for row in found], [("apps/paint/window.png", 24)])
        self.assertEqual(found[0]["roles"], known[word])
        self.assertEqual(found[0]["box"], dict(x=0, y=0, width=8, height=3))
        crop = output / found[0]["crop"]
        self.assertEqual(gallery.Image.read(crop), gallery.Image.read(output / "apps/paint/window.png"))
        self.assertIn("1 Original-only colour finding across 1 surface", (output / "original-colours.txt").read_text())
        colour = "#{:02x}{:02x}{:02x}".format(red, green, blue)
        with patch.object(gallery, "content_allowances", return_value=[("apps/paint/*", int(colour[1:], 16), "a document")]):
            self.assertEqual(gallery.check_original_colours(output, ["apps"]), [])
        self.assertFalse(crop.exists(), "rechecks retire crops of findings now allowed")

    def test_trusted_surface_mask_excludes_protected_pixels_and_still_catches_adjacent_leak(self):
        import struct

        def encode_mask(width, height, bits):
            runs, current, run = [], False, 0
            for bit in bits:
                if bool(bit) == current:
                    run += 1
                else:
                    runs.append(run)
                    current = bool(bit)
                    run = 1
            runs.append(run)
            return gallery.TRUSTED_MASK_MAGIC + struct.pack(f"<II{len(runs)}I", width, height, *runs)

        output = self.temp_dir()
        (output / "shell").mkdir(parents=True)
        # 20x10 picture: left 6x5 block is TrustedSurface in Original #161616,
        # rest is a probe-only colour.
        probe_px = bytes([210, 10, 200, 255])
        orig_px = bytes([0x16, 0x16, 0x16, 255])
        orig_word = int.from_bytes(orig_px, "little")
        second_px = bytes([0x46, 0x46, 0x46, 255])
        second_word = int.from_bytes(second_px, "little")
        width, height = 20, 10
        pixels = bytearray(probe_px * (width * height))
        trusted = [0] * (width * height)
        for y in range(5):
            for x in range(6):
                at = y * width + x
                pixels[at * 4:at * 4 + 4] = orig_px
                trusted[at] = 1
        picture = output / "shell" / "bar-text-100.png"
        gallery.Image(width, height, bytes(pixels)).write(picture)
        atomic_file.write_bytes(picture.with_suffix(gallery.TRUSTED_MASK_SUFFIX), encode_mask(width, height, trusted))
        with patch.object(gallery, "original_colours", return_value={orig_word: ["shell.bar"], second_word: ["shell.bar_edge"]}), \
                patch.object(gallery, "content_allowances", return_value=[]):
            self.assertEqual(gallery.check_original_colours(output, ["shell"]), [])
            report = (output / "original-colours.txt").read_text()
            self.assertIn("0 Original-only colour findings across 0 surfaces", report)
            self.assertIn("Excluded TrustedSurface pixels on 1 picture.", report)

            # Introduce an untrusted leak of the exact same #161616 colour right
            # beside the trusted region (x=12..18, y=4..8 -> 24 pixels) plus a
            # second leaked colour on the same surface so findings != surfaces.
            for y in range(4, 8):
                for x in range(12, 18):
                    at = y * width + x
                    pixels[at * 4:at * 4 + 4] = orig_px
            for y in range(8, 10):
                for x in range(0, 12):
                    at = y * width + x
                    pixels[at * 4:at * 4 + 4] = second_px
            gallery.Image(width, height, bytes(pixels)).write(picture)
            found = gallery.check_original_colours(output, ["shell"])
        by_colour = {row["colour"]: row for row in found}
        self.assertEqual(set(by_colour), {"#161616", "#464646"})
        # Only the 24 untrusted #161616 pixels are counted and boxed; the
        # 30 trusted #161616 pixels at (0..6, 0..5) are excluded from box too.
        self.assertEqual(by_colour["#161616"]["pixels"], 24)
        self.assertEqual(by_colour["#161616"]["box"], dict(x=12, y=4, width=6, height=4))
        self.assertEqual(by_colour["#464646"]["pixels"], 24)
        report = (output / "original-colours.txt").read_text()
        self.assertIn("2 Original-only colour findings across 1 surface", report)

    def test_corrupt_or_mismatched_trusted_mask_is_refused(self):
        import struct

        output = self.temp_dir()
        picture = output / "frame.png"
        gallery.Image(4, 2, bytes([1, 2, 3, 255]) * 8).write(picture)
        mask = picture.with_suffix(gallery.TRUSTED_MASK_SUFFIX)
        atomic_file.write_bytes(mask, b"bad")
        with self.assertRaisesRegex(ValueError, "invalid trusted-surface mask header"):
            gallery.read_trusted_runs(picture, 4, 2)
        atomic_file.write_bytes(mask, gallery.TRUSTED_MASK_MAGIC + struct.pack("<III", 3, 2, 6))
        with self.assertRaisesRegex(ValueError, "3x2, expected 4x2"):
            gallery.read_trusted_runs(picture, 4, 2)
        atomic_file.write_bytes(mask, gallery.TRUSTED_MASK_MAGIC + struct.pack("<III", 4, 2, 5))
        with self.assertRaisesRegex(ValueError, "covers 5 of 8 pixels"):
            gallery.read_trusted_runs(picture, 4, 2)

    def test_content_allowances_name_a_surface_a_colour_and_a_reason(self):
        for surface, colour, reason in gallery.content_allowances():
            self.assertTrue(surface and reason, (surface, reason))
            self.assertLessEqual(colour, 0xffffff)

    def test_baseline_renders_inside_its_seal_before_exporting_pictures(self):
        root = self.temp_dir()
        checkout = root / "checkout"
        checkout.mkdir()
        destination = root / "gallery" / "against" / "revision"

        def render(source, output, areas, theme):
            self.assertEqual(theme, gallery.Choice("original", "Original"))
            self.assertEqual(source, checkout)
            self.assertTrue(output.is_relative_to(checkout / ".artifacts"))
            self.assertEqual(areas, ["mutator"])
            (output / "mutator").mkdir(parents=True)
            PIXEL.write(output / "mutator" / "frame.png")

        with patch.object(gallery, "render", side_effect=render):
            gallery.render_baseline(checkout, destination, ["mutator"])
        self.assertTrue((destination / "mutator" / "frame.png").is_file())
        self.assertFalse((checkout / ".artifacts" / "style-gallery").exists())

    def test_fixture_registry_copies_only_new_helpers_and_test_hooks(self):
        registry = json.loads((ROOT / "scripts/style_gallery_fixtures.json").read_text())
        root = self.temp_dir()
        for fixture in registry["fixtures"]:
            source = root / fixture["source"]
            source.parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(source, "// baseline production bytes\n" + fixture["marker"] + "\n// baseline tail\n")
        rows = root / "crates/seeddesk-mutator/src/frontend/tests/chat_row_gallery.rs"
        rows.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(rows, "fn gallery() {}\n")
        gallery.install_fixtures(root)
        for fixture in registry["fixtures"]:
            source = (root / fixture["source"]).read_text()
            self.assertIn("// baseline production bytes", source)
            self.assertIn("// baseline tail", source)
            self.assertIn(fixture["hook"], source)
            if "fixture" in fixture:
                installed = (root / fixture["fixture"]).read_text()
                source = (ROOT / fixture["fixture"]).read_text()
                self.assertEqual(installed, gallery.fixture_body(fixture))
                self.assertNotIn(gallery.THEME_SELECTION_MARKER, installed)
                if not fixture.get("inline_helpers"):
                    self.assertEqual(
                        [line for line in source.splitlines() if gallery.THEME_SELECTION_MARKER not in line],
                        installed.splitlines(),
                    )
        gallery.install_fixtures(root)
        self.assertEqual(rows.read_text(), "pub(super) fn gallery() {}\n")

    def test_pre_split_baseline_receives_printing_and_helpers_without_new_crates(self):
        registry = json.loads((ROOT / "scripts/style_gallery_fixtures.json").read_text())
        root = self.temp_dir()
        for fixture in registry["fixtures"]:
            if fixture.get("owner_absent_before"):
                continue
            location = {**fixture, **fixture.get("previous_locations", [{}])[0]}
            source = root / location["source"]
            source.parent.mkdir(parents=True, exist_ok=True)
            marker = fixture.get("previous_markers", [fixture["marker"]])[0]
            atomic_file.write_text(source, "// unchanged painter\n" + marker + "\n")
        rows = root / "crates/seeddesk-mutator/src/frontend/tests/chat_row_gallery.rs"
        rows.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(rows, "fn gallery() {}\n")
        gallery.install_fixtures(root)
        toolkit = root / "crates/apps/seeddesk-app-toolkit/src"
        helpers = (toolkit / "style_gallery.rs").read_text()
        self.assertIn("pub fn profiles(", helpers)
        self.assertIn("pub fn keep(", helpers)
        self.assertNotIn("seeddesk_app_widgets", helpers)
        self.assertIn("fn style_gallery_printing()", (toolkit / "printing/style_gallery.rs").read_text())
        self.assertFalse((root / "crates/apps/seeddesk-app-widgets").exists())
        self.assertFalse((root / "crates/apps/seeddesk-app-documents").exists())
        self.assertIn("// unchanged painter", (toolkit / "lib.rs").read_text())
        gallery.install_fixtures(root)

    def test_widget_render_selects_printing_in_its_actual_owner(self):
        forms = ("apps/settings/Cargo.toml", ["seeddesk-control-ui"])
        expected = {
            (): [("apps/calculator/Cargo.toml", ["seeddesk-app-toolkit"]), forms],
            ("seeddesk-app-documents",): [
                ("apps/calculator/Cargo.toml", ["seeddesk-app-toolkit", "seeddesk-app-documents"]), forms],
            ("seeddesk-app-documents", "seeddesk-app-file-browser"): [
                ("apps/file-explorer/Cargo.toml", ["seeddesk-app-file-browser"]),
                ("apps/notepad/Cargo.toml", ["seeddesk-app-documents"]), forms],
        }
        for owners, runs in expected.items():
            with self.subTest(owners=owners):
                root = self.temp_dir()
                for owner in owners:
                    manifest = root / "crates/apps" / owner / "Cargo.toml"
                    manifest.parent.mkdir(parents=True)
                    atomic_file.write_text(manifest, "[package]\n")
                calls = []

                def draw(source, args, environment, **kwargs):
                    self.assertEqual(source, root)
                    calls.append(args)
                    PIXEL.write(Path(environment["SEEDDESK_APP_FRAME_DIR"]) / "fixture.png")

                with patch.object(gallery, "command", side_effect=draw):
                    gallery.draw_area(root, root / "gallery", "widgets", gallery.Choice("original", "Original"))
                self.assertEqual(
                    [(call[call.index("--manifest-path") + 1],
                      [call[i + 1] for i, value in enumerate(call) if value == "-p"]) for call in calls],
                    runs,
                )

    def test_optional_printing_is_drawn_in_its_own_workspace_with_the_feature(self):
        root = self.temp_dir()
        for owner, text in (
            ("seeddesk-app-documents", "[package]\n\n[features]\nprinting = []\n"),
            ("seeddesk-app-file-browser", "[package]\n"),
        ):
            manifest = root / "crates/apps" / owner / "Cargo.toml"
            manifest.parent.mkdir(parents=True)
            atomic_file.write_text(manifest, text)
        calls = []

        def draw(source, args, environment, **kwargs):
            calls.append(args)
            PIXEL.write(Path(environment["SEEDDESK_APP_FRAME_DIR"]) / "fixture.png")

        with patch.object(gallery, "command", side_effect=draw):
            gallery.draw_area(root, root / "gallery", "widgets", gallery.Choice("original", "Original"))
        printing = calls[1]
        self.assertEqual(printing[printing.index("--manifest-path") + 1], "crates/apps/seeddesk-app-documents/Cargo.toml")
        self.assertEqual(printing[printing.index("--features") + 1], "printing")
        self.assertNotIn("-p", printing)
        self.assertEqual(printing[-2:], ["--", "style_gallery"])

    def test_shell_render_selects_only_picture_emitting_gallery_fixtures(self):
        root = self.temp_dir()
        calls = []

        def draw(source, args, environment, **kwargs):
            self.assertEqual(source, root)
            calls.append(args)
            PIXEL.write(Path(environment["SEEDDESK_APP_FRAME_DIR"]) / "bar-text-100.png")

        with patch.object(gallery, "command", side_effect=draw):
            gallery.draw_area(root, root / "gallery", "shell", gallery.Choice("original", "Original"))
        self.assertEqual(len(calls), 1)
        args = calls[0]
        self.assertIn("--", args)
        self.assertEqual(
            args[:args.index("--")],
            ["./scripts/cargo.sh", "test", "--release", "-p", "seeddesk-desktop", "--no-default-features", "--bin", "seeddesk-desktop"],
        )
        filters = args[args.index("--") + 1:]
        self.assertEqual(filters, ["style_gallery_shell", "style_gallery_particles"])
        self.assertNotIn("style_gallery", filters)
        trusted_mask_test = (
            "desktop::tests::themed_shell::"
            "style_gallery_scene_picture_tracks_trusted_pixels_and_clears_under_untrusted_paint"
        )
        self.assertFalse(any(flt in trusted_mask_test for flt in filters))


def filtered_png(path, width, height, channels, pixels, filters):
    """`pixels` written as a PNG whose rows use `filters`, row by row, by
    PNG's own definition of each filter, so a decoder is held to the format
    rather than to one encoder's choices."""
    import struct
    import zlib
    stride = width * channels
    rows, above = bytearray(), bytes(stride)
    for y in range(height):
        row = pixels[y * stride:(y + 1) * stride]
        kind = filters[y % len(filters)]
        filtered = bytearray(stride)
        for x in range(stride):
            left = row[x - channels] if x >= channels else 0
            up = above[x]
            corner = above[x - channels] if x >= channels else 0
            if kind == 0:
                predicted = 0
            elif kind == 1:
                predicted = left
            elif kind == 2:
                predicted = up
            elif kind == 3:
                predicted = (left + up) // 2
            else:
                estimate = left + up - corner
                distances = [abs(estimate - value) for value in (left, up, corner)]
                predicted = (left, up, corner)[distances.index(min(distances))]
            filtered[x] = (row[x] - predicted) & 255
        rows += bytes([kind]) + filtered
        above = row

    def chunk(kind, payload):
        return struct.pack(">I", len(payload)) + kind + payload + struct.pack(">I", zlib.crc32(kind + payload))
    colour = {3: 2, 4: 6}[channels]
    atomic_file.write_bytes(path, b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, colour, 0, 0, 0))
                            + chunk(b"IDAT", zlib.compress(bytes(rows))) + chunk(b"IEND", b""))


def interface_like(width, height, channels, seed):
    """A picture with what interfaces have: flat panels, rows repeating
    the row above, edges, and a band of irregular detail."""
    import random
    chance = random.Random(seed)
    pixels = bytearray()
    for y in range(height):
        if y and y % 5 in (1, 2):
            pixels += pixels[-width * channels:]
            continue
        row = bytearray()
        for x in range(width):
            if y % 7 == 3 and x > width // 4:
                pixel = [chance.randrange(256) for _ in range(channels)]
            elif x < width // 3:
                pixel = [20, 30, 40, 255][:channels]
            elif x % 9 == 4:
                pixel = [200, 210, 220, 128][:channels]
            else:
                pixel = [20 + y, 30, 40 + x % 3, 255][:channels]
            row += bytes(pixel)
        pixels += row
    return bytes(pixels)


class Decoding(_GalleryTestCase):
    """The gallery reads the pictures it composes, which a person's review
    and every comparison stand on, exactly."""

    def test_every_filter_is_undone_exactly_in_rgb_and_rgba(self):
        path = self.temp_dir() / "picture.png"
        for channels in (3, 4):
            for filters in ([0], [1], [2], [3], [4], [4, 4, 2, 1, 3, 0], [2, 4]):
                for seed in range(3):
                    width, height = 23 + seed, 17
                    pixels = interface_like(width, height, channels, seed)
                    filtered_png(path, width, height, channels, pixels, filters)
                    image = gallery.Image.read(path)
                    expected = pixels if channels == 4 else b"".join(pixels[i:i + 3] + b"\xff" for i in range(0, len(pixels), 3))
                    self.assertEqual((image.width, image.height, bytes(image.pixels)), (width, height, expected), (channels, filters, seed))

    def test_a_row_is_undone_as_png_defines_it_whatever_runs_it_holds(self):
        import random
        chance = random.Random(7)
        for _ in range(300):
            channels = chance.choice((3, 4))
            width = chance.randrange(1, 12) * channels
            above = bytes(chance.choice((0, 0, 5, 255, chance.randrange(256))) for _ in range(width))
            raw = bytes(chance.choice((0, 0, 0, 1, chance.randrange(256))) for _ in range(width))
            for kind in range(5):
                row = bytearray(width)
                for x in range(width):
                    left = row[x - channels] if x >= channels else 0
                    up, corner = above[x], above[x - channels] if x >= channels else 0
                    estimate = left + up - corner
                    distances = [abs(estimate - value) for value in (left, up, corner)]
                    predicted = [0, left, up, (left + up) // 2, (left, up, corner)[distances.index(min(distances))]][kind]
                    row[x] = (raw[x] + predicted) & 255
                self.assertEqual(bytes(gallery.unfiltered(kind, raw, above, channels)), bytes(row), (kind, channels, raw, above))


class Themes(_GalleryTestCase):
    """Which theme a gallery draws, what it is called, and a draft."""

    def test_a_theme_is_called_by_its_label(self):
        root = self.temp_dir()
        (root / gallery.THEMES).mkdir(parents=True)
        atomic_file.write_text(root / gallery.THEMES / "sci-fi.json", json.dumps({"name": "sci-fi", "label": "Sci-Fi"}))
        atomic_file.write_text(root / gallery.THEMES / "plain.json", "{}\n")
        (root / gallery.EFFECTS).mkdir(parents=True)
        atomic_file.write_text(root / gallery.EFFECTS / "colour-fringes.glsl", "\n")
        self.assertEqual(gallery.chosen("Sci-Fi", root), gallery.Choice("sci-fi", "Sci-Fi"))
        self.assertEqual(gallery.chosen("plain", root).label, "plain")
        self.assertEqual(gallery.chosen("probe", root).label, "Probe")
        self.assertEqual(gallery.chosen("effect-colour-fringes", root).label, "Original with colour fringes")
        self.assertEqual(gallery.chosen("original").label, "Original")

    def test_review_pictures_are_headed_by_the_theme_s_label(self):
        root = self.temp_dir()
        pictures = ReviewPictures()
        pictures.review_set(root)
        pictures.gallery_with(root / "out", [200, 190, 180, 255])
        written = gallery.review(root / "out", gallery.Choice("sci-fi", "Sci-Fi"), root=root)
        self.assertTrue((root / "out" / "review.txt").read_text().startswith("Review pictures of the Sci-Fi style gallery."))
        heading = gallery.Image.read(written[0]).crop(0, 0, 240, gallery.TITLE_HEIGHT)
        expected = gallery.Image.blank(240, gallery.TITLE_HEIGHT)
        expected.fill(0, 0, 240, gallery.TITLE_HEIGHT, gallery.REVIEW_PAGE)
        gallery.draw_text(expected, gallery.REVIEW_MARGIN, 12, gallery.fitted("Sci-Fi: The desktop", 240 - 2 * gallery.REVIEW_MARGIN, gallery.TITLE_SCALE), gallery.REVIEW_TEXT, gallery.TITLE_SCALE)
        self.assertEqual(heading.pixels, expected.pixels)
        gallery.review(root / "out", gallery.Choice("sci-fi", "Sci-Fi", b"{}"), root=root)
        self.assertIn("Sci-Fi style gallery (a draft)", (root / "out" / "review.txt").read_text())

    def test_a_draft_is_read_for_its_name_and_label_and_refused_under_a_gallery_name(self):
        root = self.temp_dir()
        path = root / "draft.json"
        written = json.dumps({"schema": 1, "name": "aurora", "label": "Aurora", "palette": {}}).encode()
        atomic_file.write_bytes(path, written)
        self.assertEqual(gallery.drafted(path), gallery.Choice("aurora", "Aurora", written))
        for document, refusal in [
            ("{", "is not JSON"),
            ("[]", "needs a name"),
            (json.dumps({"name": "Aurora", "label": "A"}), "needs a name"),
            (json.dumps({"name": "probe", "label": "A"}), "keeps for the themes it generates"),
            (json.dumps({"name": "effect-crt", "label": "A"}), "keeps for the themes it generates"),
            (json.dumps({"name": "aurora", "label": " "}), "needs a label"),
        ]:
            atomic_file.write_text(path, document)
            with self.assertRaisesRegex(ValueError, refusal):
                gallery.drafted(path)
        with self.assertRaisesRegex(ValueError, "could not be read"):
            gallery.drafted(root / "missing.json")

    def test_a_draft_is_written_beside_every_selection_and_a_stale_one_removed(self):
        root = self.temp_dir()
        draft = gallery.Choice("aurora", "Aurora", b'{"name": "aurora"}\n')
        seen = []

        def command(_root, args, environment=None, step=None):
            directory = Path(environment["SEEDDESK_APP_FRAME_DIR"])
            seen.append(((directory / gallery.SELECTION).read_text(), (directory / gallery.DRAFT).read_bytes()))
            PIXEL.write(directory / "frame.png")

        with patch.object(gallery, "command", side_effect=command):
            gallery.render(root, root / "out", ["shell", "mutator"], draft)
        self.assertEqual(seen, [("aurora\n", draft.draft)] * 2)
        gallery.choose(root / "out" / "shell", gallery.Choice("paper", "Paper"))
        self.assertFalse((root / "out" / "shell" / gallery.DRAFT).exists())

    def test_a_draft_the_fixtures_cannot_draw_stops_the_run(self):
        root = self.temp_dir()
        runs = []

        def command(_root, args, environment=None, step=None):
            runs.append(args)
            raise subprocess.CalledProcessError(101, args, output=f"thread 'x' panicked at probe.rs:9:\n{gallery.DRAFT_REFUSED} The theme file could not be read: unknown field `glimmer`\n")

        failed = []
        with patch.object(gallery, "command", side_effect=command):
            with self.assertRaises(gallery.DraftRefused) as refusal:
                gallery.render(root, root / "out", ["shell", "mutator"], gallery.Choice("aurora", "Aurora", b"{}"), failed)
        self.assertEqual(len(runs), 1, "no other area is drawn")
        self.assertEqual(str(refusal.exception), f"{gallery.DRAFT_REFUSED} The theme file could not be read: unknown field `glimmer`")

    def test_the_option_combinations_that_cannot_work_are_refused_before_drawing(self):
        root = self.temp_dir()
        draft = root / "draft.json"
        atomic_file.write_text(draft, json.dumps({"name": "aurora", "label": "Aurora"}))
        for arguments, refusal in [
            (["--theme-file", str(draft), "--against", "HEAD"], "AGAINST compares Original"),
            (["--review-only", "--against", "HEAD"], "leave out REVIEW_ONLY"),
            (["--theme-file", str(root / "missing.json")], "could not be read"),
        ]:
            with patch.object(sys, "argv", ["style_gallery.py", *arguments]), \
                    patch.object(gallery, "render", side_effect=AssertionError("nothing is drawn")):
                with self.assertRaisesRegex(SystemExit, refusal):
                    gallery.main()
        with patch.object(sys, "argv", ["style_gallery.py", "--theme", "paper", "--theme-file", str(draft)]), \
                patch("sys.stderr"), self.assertRaises(SystemExit):
            gallery.main()


class SelectedRuns(_GalleryTestCase):
    @contextmanager
    def run_main(self, root, arguments, render=None):
        with ExitStack() as stack:
            for target, name, options in [
                (sys, "argv", {"new": ["style_gallery.py", *arguments]}),
                (gallery, "ROOT", {"new": root}),
                (gallery, "chosen", {"side_effect": lambda name: gallery.Choice(name, name.title())}),
                (gallery, "capture_source", {"return_value": {"revision": "a" * 40, "worktree_sha256": "b" * 64}}),
                (gallery, "review", {"return_value": []}),
                (gallery.TIMINGS, "write", {"return_value": "timings"}),
                (gallery, "render", {"side_effect": render}),
            ]:
                stack.enter_context(patch.object(target, name, **options))
            yield

    @contextmanager
    def run_against(self, root, arguments):
        with self.run_main(root, arguments), \
                patch.object(gallery.subprocess, "check_output", return_value="c" * 40), \
                patch.object(gallery.subprocess, "run"), \
                patch.object(gallery, "install_fixtures"), \
                patch.object(gallery, "render_baseline") as baseline:
            yield baseline

    def test_make_forwards_repeated_areas_app_and_check_only(self):
        environment = {key: value for key, value in os.environ.items() if key not in (
            "MAKEFLAGS", "MFLAGS", "MAKEOVERRIDES", "THEME", "THEME_FILE", "AREA", "APP", "CHECK_ONLY", "AGAINST", "REVIEW_ONLY")}
        for variables, expected in [
            (["THEME=probe", "AREA=shell mutator"], ["--theme", "probe", "--area", "shell", "--area", "mutator"]),
            (["APP=calculator", "AGAINST=HEAD"], ["--theme", "original", "--against", "HEAD", "--app", "calculator"]),
            (["CHECK_ONLY=1"], ["--theme", "probe", "--check-only"]),
        ]:
            with self.subTest(variables=variables):
                printed = fixture_run(["make", "--no-print-directory", "-f", "scripts/account.mk", "-n", "style-gallery", *variables], cwd=ROOT, env=environment, text=True, stdout=subprocess.PIPE, check=True).stdout
                self.assertEqual(shlex.split(printed)[3:], expected)

    def test_areas_reach_current_and_baseline_render_and_comparison(self):
        root = self.temp_dir()
        with self.run_against(root, ["--area", "mutator", "--area", "shell", "--against", "HEAD"]) as baseline, \
                patch.object(gallery, "compare") as compare:
            gallery.main()
            self.assertEqual(gallery.render.call_args.args[2], ("mutator", "shell"))
            self.assertEqual(baseline.call_args.args[2], ("mutator", "shell"))
            self.assertEqual(compare.call_args.args[3], ("mutator", "shell"))

    def test_only_the_selected_app_runs_and_baseline_keeps_the_selection(self):
        root = self.temp_dir()
        write_dummy_apps(root, ("one", "two"))
        commands = []

        def command(_root, args, environment, step=None):
            commands.append(args)
            gallery.Image.blank(2, 1).write(Path(environment["SEEDDESK_APP_FRAME_DIR"]) / "frame.png")

        with patch.object(gallery, "command", side_effect=command):
            gallery.render(root, root / "out", ["apps"], gallery.Choice("original", "Original"), app="one")
        self.assertEqual(len(commands), 1)
        self.assertIn("apps/one/Cargo.toml", commands[0])
        self.assertFalse((root / "out/apps/two").exists())
        with self.run_against(root, ["--app", "one", "--against", "HEAD"]) as baseline:
            gallery.main()
            self.assertEqual(gallery.render.call_args.args[2], ("apps",))
            self.assertEqual(gallery.render.call_args.kwargs["app"], "one")
            self.assertEqual(baseline.call_args.kwargs["app"], "one")

    def test_check_only_uses_current_allowances_and_never_renders_or_compiles(self):
        root = self.temp_dir()
        output = root / ".artifacts/style-gallery/probe"
        (output / "shell").mkdir(parents=True)
        colour = bytes([233, 233, 233, 255])
        picture = output / "shell/start-menu-text-100.png"
        gallery.Image(6, 4, colour * 24).write(picture)
        atomic_file.write_text(output / "shell" / gallery.SELECTION, "probe\n")
        gallery.index(output, ["shell"], theme=gallery.Choice("probe", "Probe"))
        atomic_file.write_text(output / "captures.json", '{"kept": "provenance"}\n')
        original = picture.read_bytes()
        with self.run_main(root, ["--check-only"], render=AssertionError("no render")), \
                patch.object(gallery, "command", side_effect=AssertionError("no compile")), \
                patch.object(gallery, "content_allowances", return_value=[]):
            with self.assertRaises(SystemExit) as ended:
                gallery.main()
            self.assertEqual(ended.exception.code, 1)
        found = json.loads((output / "original-colours.json").read_text())
        self.assertEqual(found[0]["box"], dict(x=0, y=0, width=6, height=4))
        self.assertTrue((output / found[0]["crop"]).exists())
        with self.run_main(root, ["--check-only"], render=AssertionError("no render")), \
                patch.object(gallery, "content_allowances", return_value=[("shell/start-menu*", 0xe9e9e9, "icon content")]):
            gallery.main()
        self.assertEqual(json.loads((output / "original-colours.json").read_text()), [])
        self.assertEqual(picture.read_bytes(), original)
        self.assertEqual((output / "captures.json").read_text(), '{"kept": "provenance"}\n')
        # Rechecks also respect `.trusted-mask` sidecars beside kept probe PNGs.
        import struct
        mask = picture.with_suffix(gallery.TRUSTED_MASK_SUFFIX)
        atomic_file.write_bytes(mask, gallery.TRUSTED_MASK_MAGIC + struct.pack("<IIII", 6, 4, 0, 24))
        with self.run_main(root, ["--check-only"], render=AssertionError("no render")), \
                patch.object(gallery, "content_allowances", return_value=[]):
            gallery.main()
        self.assertEqual(json.loads((output / "original-colours.json").read_text()), [])
        self.assertTrue(mask.is_file())

    def test_check_only_refuses_missing_gallery_and_incompatible_options(self):
        root = self.temp_dir()
        for arguments, refusal in [
            (["--check-only"], "No kept probe gallery"),
            (["--check-only", "--theme", "original"], "CHECK_ONLY rechecks"),
            (["--check-only", "--against", "HEAD"], "AGAINST compares Original"),
        ]:
            with self.subTest(arguments=arguments), self.run_main(root, arguments):
                with self.assertRaisesRegex(SystemExit, refusal):
                    gallery.main()
        # Local checkout vs focused worker missing-gallery guidance.
        local_env = {key: value for key, value in os.environ.items()
                     if key not in ("SEEDDESK_SDSCHEDULER_PLACED", "SEEDDESK_JOB_ID")}
        with patch.dict(os.environ, local_env, clear=True), self.run_main(root, ["--check-only"]):
            with self.assertRaises(SystemExit) as ended:
                gallery.main()
            self.assertIn("make focused CMD='make style-gallery THEME=probe'", str(ended.exception))
            self.assertIn("make style-gallery CHECK_ONLY=1", str(ended.exception))
        for marker in ("SEEDDESK_SDSCHEDULER_PLACED", "SEEDDESK_JOB_ID"):
            with self.subTest(marker=marker), \
                    patch.dict(os.environ, {**local_env, marker: "1"}, clear=True), \
                    self.run_main(root, ["--check-only"]):
                with self.assertRaises(SystemExit) as ended:
                    gallery.main()
                self.assertIn("focused workers start from a Git snapshot", str(ended.exception))
                self.assertIn("without make focused", str(ended.exception))
                self.assertIn("make style-gallery CHECK_ONLY=1", str(ended.exception))

    def test_partial_renders_preserve_compatible_scopes_and_retire_stale_selected_frames(self):
        root = self.temp_dir()
        theme = gallery.Choice("probe", "Probe")
        with patch.object(gallery, "ROOT", root):
            record = gallery.prepare_output(root / "out", ["shell", "apps"], theme, False, False)
            record["scopes"] = {"shell": {"seeddesk": "old"}, "apps": {"seeddesk": "old"}}
            output = root / "out"
            for scope in ("shell", "apps/one", "apps/two"):
                (output / scope).mkdir(parents=True, exist_ok=True)
                gallery.Image.blank(2, 1).write(output / scope / "old.png")
            atomic_file.write_text(output / "captures.json", json.dumps(record))
            kept = gallery.prepare_output(output, ["apps"], theme, False, True, "one")
            self.assertTrue((output / "shell/old.png").is_file())
            self.assertTrue((output / "apps/two/old.png").is_file())
            self.assertFalse((output / "apps/one").exists())
            self.assertEqual(kept["scopes"], {"shell": {"seeddesk": "old"}, "apps/two": {"seeddesk": "old"}})
            gallery.prepare_output(output, ["apps"], gallery.Choice("probe", "Probe", b"changed"), False, True)
            self.assertFalse((output / "shell").exists(), "different theme bytes cannot share captures")

    def test_comparison_crops_locate_changes_including_a_resized_edge(self):
        output = self.temp_dir()
        before, after = output / "before", output / "after"
        for directory in (before, after):
            (directory / "apps/one").mkdir(parents=True)
        gallery.Image.blank(50, 40).write(before / "apps/one/window.png")
        gallery.Image.blank(51, 40).write(after / "apps/one/window.png")
        gallery.compare(before, after, output, ["apps"], app="one")
        row, = json.loads((output / "comparison.json").read_text())
        self.assertEqual(row["surface"], "one/window.png")
        self.assertEqual(row["box"], dict(x=50, y=0, width=1, height=40))
        self.assertEqual(row["crop_box"], dict(x=38, y=0, width=13, height=40))
        for crop in row["crops"].values():
            image = gallery.Image.read(output / crop)
            self.assertEqual((image.width, image.height), (13, 40))
        self.assertTrue((output / "apps-difference.png").exists())
        self.assertFalse((output / "apps").exists(), "derived pictures stay outside source areas")

    def test_colour_crop_keeps_context_around_the_matching_pixels(self):
        output = self.temp_dir()
        (output / "widgets").mkdir()
        image = gallery.Image.blank(60, 50)
        image.paste(gallery.Image(6, 4, bytes([233, 233, 233, 255]) * 24), 20, 18, 6, 4)
        image.write(output / "widgets/icon.png")
        with patch.object(gallery, "original_colours", return_value={0xffe9e9e9: ["text"]}), \
                patch.object(gallery, "content_allowances", return_value=[]):
            finding, = gallery.check_original_colours(output, ["widgets"])
        self.assertEqual(finding["box"], dict(x=20, y=18, width=6, height=4))
        self.assertEqual(finding["crop_box"], dict(x=8, y=6, width=30, height=28))
        self.assertEqual(gallery.Image.read(output / finding["crop"]), image.crop(8, 6, 30, 28))
        gallery.index(output, ["widgets"])
        self.assertIn("widgets/icon.png: #e9e9e9", (output / "index.html").read_text())

    def test_capture_source_distinguishes_dirty_and_untracked_sources(self):
        root = self.temp_dir()
        subprocess.run(["git", "init", "--quiet", str(root)], check=True)
        atomic_file.write_text(root / "source", "first")
        subprocess.run(["git", "add", "source"], cwd=root, check=True)
        subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "--quiet", "-m", "fixture"], cwd=root, check=True)
        clean = gallery.capture_source(root)
        atomic_file.write_text(root / "source", "second")
        dirty = gallery.capture_source(root)
        atomic_file.write_text(root / "new-source", "third")
        untracked = gallery.capture_source(root)
        self.assertEqual(clean["revision"], dirty["revision"])
        self.assertEqual(dirty["revision"], untracked["revision"])
        self.assertEqual(len({item["worktree_sha256"] for item in (clean, dirty, untracked)}), 3)


class QuickRuns(_GalleryTestCase):
    """A review-only run draws what the review pictures show and nothing
    else, and every run says where its time went."""

    def test_the_review_set_needs_its_areas_two_repository_apps_and_one_profile(self):
        needs = gallery.review_needs(gallery.load_review())
        self.assertEqual(set(needs.patterns), {"shell", "widgets", "apps", "mutator", gallery.REPOSITORIES})
        self.assertEqual(needs.apps, 2)
        self.assertEqual(needs.profiles, ("text-100",))
        self.assertIsNone(gallery.review_needs({"pages": [{"tiles": [{"label": "Any", "picture": "shell/bar-*.png"}]}]}).profiles,
                          "a pattern naming no profile needs them all")

    def test_a_review_only_run_draws_only_the_commands_the_review_shows(self):
        root = self.temp_dir()
        write_dummy_apps(root, ("calculator", "file-explorer", "settings"))
        runs, pictures = [], {}

        def command(_root, args, environment=None, step=None):
            directory = Path(environment["SEEDDESK_APP_FRAME_DIR"])
            runs.append(" ".join(args[1:4]))
            self.assertEqual((directory / gallery.PROFILES).read_text(), "text-100\n")
            listed = (directory / gallery.PICTURES).read_text().splitlines() if (directory / gallery.PICTURES).exists() else None
            pictures[directory.name] = listed
            PIXEL.write(directory / "main-text-100.png")

        needs = gallery.review_needs(gallery.load_review())
        with patch.object(gallery, "command", side_effect=command), patch.dict(os.environ, clear=False) as environment:
            environment.pop(app_location.HOST_REPOSITORIES_ENVIRONMENT, None)
            gallery.render(root, root / "out", gallery.AREAS, gallery.Choice("paper", "Paper"), [], needs)
        self.assertEqual(runs, [
            "test --release -p",
            "--manifest-path apps/calculator/Cargo.toml test",
            "--manifest-path apps/file-explorer/Cargo.toml test",
            "--manifest-path apps/settings/Cargo.toml test",
            "test --release -p",
        ], "the shell, the shared widgets without the Control UI's forms, two apps and the Mutator")
        self.assertEqual(pictures["shell"], sorted({"title-active-idle-text-100.png", "context-menu-text-100.png", "start-menu-text-100.png",
                                                    "notification-history-text-100.png", "calendar-text-100.png", "switcher-text-100.png",
                                                    "lock-screen-password-text-100.png", "password-prompt-text-100.png"}),
                         "the shell keeps only the pictures the review names")
        self.assertIsNone(pictures["mutator"], "a pattern no fixture can match by name lists nothing")
        self.assertIsNone(pictures["file-explorer"], "an app's pictures lie below its own directory")
        self.assertEqual(list((root / "out").glob("*-contact.png")), [], "no contact sheets")

    def test_a_review_only_run_draws_the_repository_apps_the_review_shows(self):
        root = self.temp_dir()
        listing = write_repository_listing(root, [
            make_repository(root, "zeta", {"one": (True, False), "two": (True, False)}),
            make_repository(root, "alpha", {"broken": (True, False), "mail": (True, False), "notes": (True, False)}),
        ])
        drawn = []

        def output_of(_root, args, environment, step=None):
            directory = Path(environment["SEEDDESK_APP_FRAME_DIR"])
            drawn.append(directory.relative_to(root / "out" / gallery.REPOSITORIES).as_posix())
            if "broken" in args[2]:
                return 101, "error: could not compile `broken`\n"
            PIXEL.write(directory / "main-text-100.png")
            return 0, "test result: ok. 1 passed; finished in 0.10s\n"

        needs = gallery.Needs({gallery.REPOSITORIES: []}, 2, ("text-100",))
        with patch.dict(os.environ, {app_location.HOST_REPOSITORIES_ENVIRONMENT: str(listing)}), \
                patch.object(gallery, "output_of", side_effect=output_of):
            gallery.render(root / "checkout", root / "out", [gallery.REPOSITORIES], gallery.Choice("paper", "Paper"), [], needs)
        self.assertEqual(drawn, ["alpha/broken", "alpha/mail", "zeta/one"])
        self.assertEqual([(name, app) for name, app, _ in gallery.repository_pictures(root / "out")], [("alpha", "mail"), ("zeta", "one")])
        notes = (root / "out" / gallery.REPOSITORIES / "notes.txt").read_text()
        self.assertIn("alpha/broken: its style_gallery tests failed", notes)
        self.assertIn("2 more apps were not drawn", notes)

    def test_a_command_s_output_says_where_its_time_went(self):
        script = "; ".join([
            "print('    Finished `release` profile [optimized] target(s) in 1m 10s', flush=True)",
            "print('test result: ok. 2 passed; 0 failed; finished in 9.50s', flush=True)",
            "print('test result: ok. 0 passed; 0 failed; finished in 0.20s', flush=True)",
        ])
        step = {}
        with patch("builtins.print"):
            printed = gallery.command(ROOT, [sys.executable, "-c", script], dict(os.environ), step)
        self.assertIn("Finished", printed)
        self.assertEqual((step["compiling"], step["fixtures"]), (70.0, 9.7))
        self.assertNotIn("before_pool_start", step)
        with self.assertRaises(subprocess.CalledProcessError) as failure, patch("builtins.print"):
            gallery.command(ROOT, [sys.executable, "-c", "print('panicked at x'); raise SystemExit(3)"], dict(os.environ))
        self.assertIn("panicked at x", failure.exception.output)
        timings = gallery.Timings()
        with timings.step("shell") as record:
            record.update(step)
        scratch = self.temp_dir()
        summary = timings.write(scratch)
        written = json.loads((scratch / "timings.json").read_text())
        self.assertEqual([row["step"] for row in written["steps"]], ["shell"])
        self.assertRegex(summary, r"^Style gallery took [0-9]+s: shell [0-9]+s \(compiled 1m 10s, drew 10s\)$")


class ReviewPictures(_GalleryTestCase):
    """The review pictures a person is sent: their surfaces, their layout,
    and the asset repositories' apps the gallery pictures."""

    @staticmethod
    def solid(colour, width, height):
        return gallery.Image(width, height, bytes(colour) * width * height)

    def test_the_review_set_names_a_dozen_labelled_surfaces_with_whole_crops(self):
        registry = gallery.load_review()
        self.assertLessEqual(len(registry["pages"]), 2)
        self.assertEqual(len({page["name"] for page in registry["pages"]}), len(registry["pages"]))
        surfaces = list(gallery.review_surfaces(registry))
        self.assertGreaterEqual(len(surfaces), 8)
        self.assertLessEqual(len(surfaces), 20)
        self.assertEqual(len({surface["label"] for _, surface in surfaces}), len(surfaces))
        for _, surface in surfaces:
            self.assertTrue(surface["label"].isascii(), surface["label"])
            if "repository_app" in surface:
                self.assertGreaterEqual(surface["repository_app"], 1)
                continue
            for part in surface.get("parts", [surface]):
                self.assertIn(part["picture"].split("/")[0], gallery.own_areas(gallery.AREAS), part)
                self.assertIn("-text-100", part["picture"], "the review shows the standard text size")
                self.assertNotIn("contrast", part["picture"])
                if "crop" in part:
                    x, y, width, height = part["crop"]
                    self.assertTrue(x >= 0 and y >= 0 and width > 0 and height > 0, part)
                    self.assertLessEqual(width, registry["page_width"] - 2 * gallery.REVIEW_MARGIN - 2, part)
        self.assertTrue(any("repository_app" in surface for _, surface in surfaces))

    def test_a_surface_is_the_one_picture_its_pattern_names_and_otherwise_a_note(self):
        root = self.temp_dir()
        (root / "mutator").mkdir()
        pattern = "mutator/*-transcript-text-100-????????????????.png"
        for name in ["frontend.style_gallery_mutator-transcript-text-100-0123456789abcdef.png",
                     "frontend.style_gallery_mutator-transcript-text-100-contrast-0123456789abcdef.png",
                     "frontend.style_gallery_mutator-transcript-text-130-0123456789abcdef.png"]:
            self.solid([1, 2, 3, 255], 4, 4).write(root / "mutator" / name)
        path, note = gallery.find_picture(root, pattern)
        self.assertIsNone(note)
        self.assertEqual(path.name, "frontend.style_gallery_mutator-transcript-text-100-0123456789abcdef.png")
        self.assertIsNone(gallery.find_picture(root, "shell/start-menu-text-100.png")[0])
        self.assertIn("2 pictures match", gallery.find_picture(root, "mutator/*-text-100-*.png")[1])
        label, image, sources, note = gallery.surface_content(root, {"label": "Lock screen", "picture": "shell/lock-*.png"})
        self.assertIsNone(image)
        self.assertIn("no picture matches shell/lock-*.png", note)
        _, image, _, note = gallery.surface_content(root, {"label": "Outside", "picture": pattern, "crop": [10, 10, 5, 5]})
        self.assertIsNone(image)
        self.assertIn("lies outside", note)

    def test_crops_keep_exact_pixels_and_reductions_average_whole_blocks(self):
        image = gallery.Image(4, 2, bytes(range(32)))
        self.assertEqual(image.crop(1, 0, 2, 2).pixels, bytes(range(4, 12)) + bytes(range(20, 28)))
        self.assertEqual(image.crop(3, 1, 10, 10).pixels, bytes(range(28, 32)))
        self.assertIsNone(image.crop(4, 0, 1, 1))
        reduced = gallery.Image(2, 2, bytes([0, 0, 0, 255, 100, 200, 40, 255, 20, 40, 60, 255, 0, 0, 0, 255])).reduced(2)
        self.assertEqual((reduced.width, reduced.height, reduced.pixels), (1, 1, bytes([30, 60, 25, 255])))

    def test_tiles_fill_rows_in_order_and_never_cross_the_page(self):
        width = 1000
        sizes = [(400, 100), (400, 300), (300, 50), (980 - 2 * gallery.REVIEW_MARGIN, 20), (10, 10)]
        positions, height = gallery.pack(sizes, width)
        rows = [y for _, y in positions]
        self.assertEqual(rows[0], rows[1])
        self.assertGreater(rows[2], rows[1], "a tile that would cross the margin starts the next row")
        self.assertEqual(rows[2] - rows[1], 300 + gallery.REVIEW_GAP)
        self.assertGreater(rows[3], rows[2])
        for (x, y), (w, h) in zip(positions, sizes):
            self.assertGreaterEqual(x, gallery.REVIEW_MARGIN)
            self.assertLessEqual(x + w, width - gallery.REVIEW_MARGIN)
            self.assertLessEqual(y + h, height)
        self.assertEqual(sorted(positions, key=lambda p: (p[1], p[0])), positions)
        tile = gallery.labelled("A wide surface", self.solid([9, 9, 9, 255], 2400, 10), width)
        self.assertLessEqual(tile.width, width - 2 * gallery.REVIEW_MARGIN)

    def gallery_with(self, root, colour):
        """A gallery holding one 1920 x 1080 shell picture in `colour` with a
        marked block where the review set's crop starts."""
        (root / "shell").mkdir(parents=True)
        picture = self.solid(colour, 64, 48)
        picture.fill(8, 4, 2, 2, (250, 10, 20, 255))
        picture.write(root / "shell" / "start-menu-text-100.png")

    def review_set(self, root):
        (root / "scripts").mkdir()
        atomic_file.write_text(root / gallery.REVIEW, json.dumps({"schema": 1, "page_width": 240, "pages": [
            {"name": "desktop", "title": "The desktop", "tiles": [
                {"label": "Start menu", "picture": "shell/start-menu-text-100.png", "crop": [8, 4, 40, 30]},
                {"stack": [{"label": "Notification", "picture": "shell/notification-text-100.png"},
                           {"label": "From a repository", "repository_app": 1}]},
            ]}]}))

    def test_a_review_picture_shows_each_crop_at_full_size_under_its_label(self):
        root = self.temp_dir()
        self.review_set(root)
        self.gallery_with(root / "out", [200, 190, 180, 255])
        written = gallery.review(root / "out", gallery.Choice("paper", "Paper"), root=root)
        self.assertEqual([path.name for path in written], ["review-desktop.png"])
        page = gallery.Image.read(written[0])
        self.assertEqual(page.width, 240)
        words = memoryview(page.pixels).cast("I")
        marker = int.from_bytes(bytes([250, 10, 20, 255]), "little")
        marks = [index for index, word in enumerate(words) if word == marker]
        self.assertEqual(len(marks), 4, "the marked block appears once, at full size")
        x, y = marks[0] % page.width, marks[0] // page.width
        self.assertEqual([(m % page.width, m // page.width) for m in marks], [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)])
        label = page.crop(x - 1, y - gallery.LABEL_HEIGHT - 1, 100, gallery.LABEL_HEIGHT - 2)
        text = int.from_bytes(bytes(gallery.REVIEW_TEXT), "little")
        self.assertIn(text, set(memoryview(label.pixels).cast("I")), "the label is drawn above its crop")
        listing = (root / "out" / "review.txt").read_text()
        self.assertIn("Start menu: shell/start-menu-text-100.png", listing)
        self.assertIn("Notification: not shown, no picture matches shell/notification-text-100.png", listing)
        self.assertIn("From a repository: not shown, no asset repository's app was pictured in this run", listing)

    def test_against_a_revision_each_tile_is_its_drawing_beside_this_one(self):
        root = self.temp_dir()
        self.review_set(root)
        self.gallery_with(root / "out", [200, 190, 180, 255])
        self.gallery_with(root / "out" / "against" / "abc123", [20, 30, 40, 255])
        atomic_file.write_text(root / "out" / "comparison.json", json.dumps([
            {"area": "shell", "surface": "start-menu-text-100.png", "status": "changed", "changed_pixels": 3068}]))
        written = gallery.review(root / "out", gallery.Choice("original", "Original"), against=root / "out" / "against" / "abc123", root=root)
        self.assertEqual([path.name for path in written], ["review-desktop-against.png"])
        page = gallery.Image.read(written[0])
        words = memoryview(page.pixels).cast("I")
        before = words.tolist().index(int.from_bytes(bytes([20, 30, 40, 255]), "little"))
        after = words.tolist().index(int.from_bytes(bytes([200, 190, 180, 255]), "little"))
        self.assertEqual(before // page.width, after // page.width, "both drawings share a row")
        self.assertEqual(after % page.width - before % page.width, 40 + 8, "the earlier drawing is on the left")
        listing = (root / "out" / "review-against.txt").read_text()
        self.assertIn("Start menu: 3068 pixels differ", listing)
        self.assertIn("From a repository: not shown", listing)

    def test_every_printable_character_has_a_glyph_within_the_face(self):
        self.assertEqual(set(gallery.FONT), {chr(code) for code in range(32, 127)} | {"ō"})
        self.assertEqual(gallery.FONT["ō"], "0e000e1111110e")
        for character, rows in gallery.FONT.items():
            self.assertIn(len(rows), (14, 18), character)
            self.assertTrue(all(int(rows[i:i + 2], 16) < 1 << gallery.FONT_COLUMNS for i in range(0, len(rows), 2)), character)
        self.assertEqual(gallery.fitted("A long label", gallery.text_width("A long", 2), 2), "A l...")
        self.assertEqual(gallery.fitted("Short", 100, 2), "Short")


# What Cargo and the test runtime print when an app's library holds its
# gallery tests and its binary, run by `--all-targets`, selects none.
LIBRARY_PASSED_BINARY_EMPTY = """     Running unittests src/lib.rs (target/release/deps/app-0)

running 2 tests
test tests::style_gallery_main_window ... ok
test tests::style_gallery_menu ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 473 filtered out; finished in 0.46s

     Running unittests src/main.rs (target/release/deps/app-1)
The Rust job executed no test; every selected test was skipped or the selection was empty.
error: test failed, to rerun pass `--bin app`

Caused by:
  process didn't exit successfully: `python3 scripts/rust_test_runtime.py target/release/deps/app-1 style_gallery` (exit status: 1)
error: 1 target failed:
    `--bin app`
"""


class RepositoryApps(_GalleryTestCase):
    """The apps of the asset repositories the host names, and only those."""

    def repository(self, root, name, apps):
        return make_repository(root, name, apps)

    def test_without_the_host_list_no_repository_is_pictured(self):
        root = self.temp_dir()
        with patch.dict(os.environ, clear=False) as environment:
            environment.pop(app_location.HOST_REPOSITORIES_ENVIRONMENT, None)
            with patch.object(gallery, "command", side_effect=AssertionError("nothing builds")):
                gallery.render(root, root / "out", [gallery.REPOSITORIES], gallery.Choice("paper", "Paper"))
            self.assertIn("No asset repositories were named", (root / "out" / gallery.REPOSITORIES / "notes.txt").read_text())
            self.assertFalse((root / "out" / f"{gallery.REPOSITORIES}-contact.png").exists())

    def test_each_named_repository_app_with_a_fixture_is_drawn_under_the_theme(self):
        root = self.temp_dir()
        listing = write_repository_listing(root, [
            self.repository(root, "our-apps", {"mail": (True, False), "plain": (False, False), "daemon": (True, True)}),
            self.repository(root, "tools", {"broken": (True, False)}),
        ])
        runs = []

        def output_of(_root, args, environment, step=None):
            directory = Path(environment["SEEDDESK_APP_FRAME_DIR"])
            runs.append((args[2], (directory / gallery.SELECTION).read_text()))
            self.assertIn("--no-fail-fast", args)
            if "broken" in args[2]:
                return 101, "error[E0425]: cannot find value `window` in this scope\nerror: could not compile `broken`\n"
            PIXEL.write(directory / "main-text-100.png")
            PIXEL.write(directory / "tests_style_gallery_main_window-01-1x1@1.png")
            # The library holds the fixture; the binary selects nothing.
            return 101, LIBRARY_PASSED_BINARY_EMPTY

        with patch.dict(os.environ, {app_location.HOST_REPOSITORIES_ENVIRONMENT: str(listing)}), \
                patch.object(gallery, "command", side_effect=AssertionError("repository apps run through output_of")), \
                patch.object(gallery, "output_of", side_effect=output_of):
            gallery.render(root / "checkout", root / "out", [gallery.REPOSITORIES], gallery.Choice("paper", "Paper"))
        self.assertEqual(runs, [("app-repositories/our-apps/mail/Cargo.toml", "paper\n"),
                                ("app-repositories/tools/broken/Cargo.toml", "paper\n")])
        self.assertTrue((root / "checkout" / "app-repositories" / "our-apps").is_symlink())
        area = root / "out" / gallery.REPOSITORIES
        self.assertEqual([p.name for p in (area / "our-apps" / "mail").glob("*.png")], ["main-text-100.png"])
        notes = (area / "notes.txt").read_text()
        self.assertIn("our-apps/daemon: noninteractive", notes)
        self.assertIn("our-apps/plain: not pictured, because its tests hold no style_gallery fixture", notes)
        self.assertIn("tools/broken: its style_gallery tests failed (exit status 101)", notes)
        self.assertNotIn("our-apps/mail", notes)
        self.assertTrue((root / "out" / f"{gallery.REPOSITORIES}-contact.png").is_file())
        self.assertEqual([(name, app) for name, app, _ in gallery.repository_pictures(root / "out")], [("our-apps", "mail")])

    def test_a_target_holding_no_gallery_test_is_no_failure_and_a_real_one_is(self):
        self.assertTrue(gallery.failed_only_where_nothing_was_selected(LIBRARY_PASSED_BINARY_EMPTY))
        self.assertFalse(gallery.failed_only_where_nothing_was_selected("test result: ok. 2 passed\n"),
                         "a run that failed nowhere did not fail where nothing was selected")
        failed_test = LIBRARY_PASSED_BINARY_EMPTY.replace("test result: ok. 2 passed", "test result: FAILED. 1 passed; 1 failed")
        self.assertFalse(gallery.failed_only_where_nothing_was_selected(failed_test))
        crashed = LIBRARY_PASSED_BINARY_EMPTY + "error: test failed, to rerun pass `--lib`\n\nCaused by:\n  process didn't exit successfully: `deps/app-1` (signal: 11)\n"
        self.assertFalse(gallery.failed_only_where_nothing_was_selected(crashed),
                         "one more executable failed than selected nothing")

    def test_a_repository_app_selection_draws_only_its_fixtures(self):
        root = self.temp_dir()
        listing = write_repository_listing(root, [
            self.repository(root, "our-apps", {"one": (True, False), "two": (True, False)}),
        ], filename="repositories.json")
        commands = []

        def output_of(_root, args, environment, step=None):
            commands.append(args)
            gallery.Image.blank(2, 1).write(Path(environment["SEEDDESK_APP_FRAME_DIR"]) / "main-text-100.png")
            return 0, "test result: ok. 1 passed"

        with patch.dict(os.environ, {app_location.HOST_REPOSITORIES_ENVIRONMENT: str(listing)}), \
                patch.object(gallery, "output_of", side_effect=output_of):
            self.assertEqual(gallery.selected_app("our-apps/one", root), (gallery.REPOSITORIES, "our-apps/one"))
            gallery.render(root / "checkout", root / "out", [gallery.REPOSITORIES], gallery.Choice("original", "Original"), app="our-apps/one")
        self.assertEqual(len(commands), 1)
        self.assertEqual(commands[0][2], "app-repositories/our-apps/one/Cargo.toml")
        self.assertFalse((root / "out/repositories/our-apps/two").exists())
        self.assertIn("Selected app our-apps/one", (root / "out/repositories/notes.txt").read_text())

    def test_a_built_in_app_whose_gallery_test_is_in_another_target_is_drawn(self):
        root = self.temp_dir()
        write_dummy_apps(root, ("paint", "seedterm"))
        failed_test = LIBRARY_PASSED_BINARY_EMPTY.replace("test result: ok. 2 passed", "test result: FAILED. 1 passed; 1 failed")
        runs = []

        def command(_root, args, environment=None, step=None):
            app = Path(args[2]).parent.name
            runs.append(app)
            self.assertIn("--no-fail-fast", args, "every target runs, whichever one holds the gallery test")
            PIXEL.write(Path(environment["SEEDDESK_APP_FRAME_DIR"]) / "main-text-100.png")
            raise subprocess.CalledProcessError(101, args, output=LIBRARY_PASSED_BINARY_EMPTY if app == "paint" else failed_test)

        with patch.object(gallery, "command", side_effect=command), \
                self.assertRaises(subprocess.CalledProcessError, msg="a real failure still stops a baseline's run"):
            gallery.render(root, root / "out", ["apps"], gallery.Choice("original", "Original"))
        self.assertEqual(runs, ["paint", "seedterm"], "a target that selected nothing does not stop the area")
        self.assertTrue((root / "out" / "apps" / "paint" / "main-text-100.png").is_file())

    def test_a_comparison_and_the_probe_check_cover_seeddesks_own_areas(self):
        self.assertEqual(gallery.own_areas(gallery.AREAS), ("shell", "widgets", "apps", "mutator"))

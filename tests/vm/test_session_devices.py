"""Deterministic USB/IP exchanges for the guest's harmless USB HID fixture."""

import errno
import struct
import unittest

from vm_acceptance.session_devices import USBIP_DEVICE


scope = {}
exec(compile(USBIP_DEVICE, "guest-usbip-device", "exec"), scope)
UsbIpHid = scope["UsbIpHid"]


def submit(sequence, setup=bytes(8), *, direction=1, length=64, endpoint=0, packets=0):
    return (struct.pack(">IIIII", 1, sequence, 0x10001, direction, endpoint)
            + struct.pack(">Iiiii8s", 0, length, -1, packets, 0, setup))


def control(kind, request, value=0, *, length=0):
    return struct.pack("<BBHHH", kind, request, value, 0, length)


class UsbIpHidTests(unittest.TestCase):
    def setUp(self):
        self.device = UsbIpHid("fixture-serial")

    def reply(self, setup, *, direction=1, length=64, payload=b""):
        result = self.device.exchange(submit(7, setup, direction=direction, length=length), payload)
        self.assertIsNotNone(result)
        # A response echoes only the sequence; device/direction/endpoint are
        # zero on the server side of the kernel's USB/IP wire contract.
        self.assertEqual(result[:20], bytes.fromhex("00000003 00000007 00000000 00000000 00000000"))
        status, actual, start, packets, errors = struct.unpack(">iiiii", result[20:40])
        self.assertEqual((start, packets, errors, result[40:48]), (-1, 0, 0, bytes(8)))
        data = result[48:]
        self.assertEqual(len(data), actual if direction else 0)
        return status, actual, data

    def descriptor(self, kind, number=0, length=255):
        status, _, data = self.reply(control(0x80 if kind < 0x20 else 0x81, 6,
                                           kind << 8 | number, length=length), length=length)
        self.assertEqual(status, 0)
        return data

    def test_enumeration_exposes_one_usb_hid_interface_and_a_safe_report(self):
        self.assertEqual(self.descriptor(1, length=8), self.device.DEVICE[:8])
        device = self.descriptor(1)
        self.assertEqual(len(device), 18)
        self.assertEqual(struct.unpack("<HH", device[8:12]), (0xf055, 0x5678))
        self.assertEqual(device[4:7], bytes(3))
        configuration = self.descriptor(2)
        self.assertEqual(struct.unpack("<H", configuration[2:4])[0], len(configuration))
        self.assertEqual(configuration[4], 1)
        self.assertEqual(configuration[9:18], bytes((9, 4, 0, 0, 1, 3, 0, 0, 0)))
        self.assertEqual(configuration[18:27], self.descriptor(0x21))
        self.assertEqual(configuration[27:], bytes((7, 5, 0x81, 3, 64, 0, 10)))
        report = self.descriptor(0x22)
        self.assertEqual(struct.unpack("<H", configuration[25:27])[0], len(report))
        # Exercise the unchanged classifier, rather than guessing that this
        # vendor report is safe because the fixture calls it harmless.
        from root_package_client import call
        self.assertTrue(call("privileged_service.operations.hid_grant.descriptor", "safe_report", report))

    def test_strings_and_control_requests_complete_the_hid_enumeration(self):
        self.assertEqual(self.descriptor(3, 0), bytes.fromhex("04030904"))
        self.assertEqual(self.descriptor(3, 3)[2:].decode("utf-16-le"), "fixture-serial")
        self.assertEqual(self.descriptor(3, 2, length=2), bytes((42, 3)))
        self.assertEqual(self.reply(control(0x80, 0, length=2))[2], bytes(2))
        self.assertEqual(self.reply(control(0x80, 8, length=1))[2], b"\x01")
        for setup in (control(0, 5, 4), control(0, 9, 1), control(1, 11),
                      control(0x21, 10), control(0x21, 11, 1)):
            self.assertEqual(self.reply(setup, direction=0, length=0), (0, 0, b""))
        self.assertEqual(self.reply(control(0x21, 9, length=3), direction=0,
                                    length=3, payload=b"abc"), (0, 3, b""))
        self.assertEqual(self.reply(control(0xa1, 1, length=64))[2], bytes(64))
        self.assertEqual(self.reply(control(0x80, 6, 0x0600, length=10)),
                         (-errno.EPIPE, 0, b""))

    def test_pending_interrupts_emit_no_input_and_unlink_the_exact_request(self):
        self.assertIsNone(self.device.exchange(submit(11, endpoint=1)))
        self.assertIsNone(self.device.exchange(submit(12, endpoint=1)))
        unlink = struct.pack(">IIIIII24x", 2, 13, 0x10001, 0, 0, 11)
        self.assertEqual(self.device.exchange(unlink),
                         struct.pack(">IIIIII24x", 4, 13, 0, 0, 0, 2**32 - errno.ECONNRESET))
        self.assertEqual(self.device.pending, {12})
        self.assertEqual(struct.unpack(">i", self.device.exchange(unlink)[20:24])[0], 0)

    def test_malformed_or_isochronous_transfers_cannot_allocate_unbounded_input(self):
        for header, payload in ((b"short", b""), (submit(1, length=-1), b""),
                                (submit(1, length=4097), b""), (submit(1, packets=2), b""),
                                (submit(1, direction=0, length=4), b"abc"),
                                (submit(1), b"unexpected")):
            with self.subTest(header=header, payload=payload), self.assertRaises(ValueError):
                self.device.exchange(header, payload)
        self.assertIsNone(self.device.exchange(submit(1, endpoint=1, packets=-1)))
        with self.assertRaises(ValueError):
            self.device.exchange(submit(1, endpoint=1))


class DeviceObservationStatusTests(unittest.TestCase):
    def guest(self, *, failing=None, output="", status=255, nodes="/dev/snd/controlC0", permissions=""):
        import subprocess
        class Guest:
            def ssh(self, command, *, check=True):
                code = status if failing and command.startswith(failing) else 0
                text = output if code else nodes if command.startswith("find ") else permissions if command.startswith("for node") else ""
                result = subprocess.CompletedProcess(command, code, text, "observation error")
                if check and code:
                    raise subprocess.CalledProcessError(code, command, text, result.stderr)
                return result
        return Guest()

    def test_device_enumeration_and_permission_failures_are_observation_errors(self):
        import subprocess
        from vm_acceptance import session_devices as devices
        for verify in (devices.verify_the_desktop_user_can_open_the_sound_devices,
                       devices.verify_the_desktop_opens_no_hid_device_it_was_not_told_to):
            for failing in ("find ", "for node"):
                for output in ("", "/dev/partial"):
                    with self.subTest(verify=verify.__name__, failing=failing, output=output), self.assertRaises(subprocess.CalledProcessError):
                        verify(self.guest(failing=failing, output=output))

    def test_healthy_empty_hid_and_actual_forbidden_access_keep_their_meaning(self):
        from vm_acceptance import session_devices as devices
        devices.verify_the_desktop_opens_no_hid_device_it_was_not_told_to(self.guest(nodes=""))
        devices.verify_the_desktop_user_can_open_the_sound_devices(self.guest())
        for verify in (devices.verify_the_desktop_user_can_open_the_sound_devices,
                       devices.verify_the_desktop_opens_no_hid_device_it_was_not_told_to):
            with self.subTest(verify=verify.__name__), self.assertRaises(RuntimeError):
                verify(self.guest(permissions="/dev/forbidden"))

    def test_lock_marker_distinguishes_absence_presence_and_failed_observation(self):
        from vm_acceptance.shell_session import verify_lock_intruder_marker_absent
        verify_lock_intruder_marker_absent(self.guest(failing="test -e", status=1))
        with self.assertRaises(RuntimeError):
            verify_lock_intruder_marker_absent(self.guest(failing="test -e", status=0))
        for status in (2, 255, -9):
            with self.subTest(status=status), self.assertRaisesRegex(RuntimeError, f"status {status}: observation error"):
                verify_lock_intruder_marker_absent(self.guest(failing="test -e", status=status))

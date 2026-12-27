"""Offline network lifecycle tests. No real network commands."""
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
from python import ldn_backend as backend


class RadioTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dev = Path(tmp.name) / "wifi0"
        self.dev.mkdir()
        (self.dev / "flags").write_text("0x1")
        for name, value in [("SYS_NET", self.dev.parent), ("log", lambda *a, **kw: None)]:
            obj = patch.object(backend, name, value)
            obj.start()
            self.addCleanup(obj.stop)
        cmd = patch.object(backend, "run_cmd")
        self.run_cmd = cmd.start()
        self.addCleanup(cmd.stop)
        sleep = patch.object(backend.time, "sleep")
        sleep.start()
        self.addCleanup(sleep.stop)

    def test_preflight(self):
        for result in ([FileNotFoundError()], ["ethernet:connected", ""],
                       ["ethernet:connected", "100 (connected)"], ["ethernet:connected (externally)"]):
            self.run_cmd.side_effect = result
            with self.assertRaises(RuntimeError):
                backend.check_radio_preconditions("wifi0", False)
        self.run_cmd.side_effect = ["ethernet:connected", "30 (disconnected)"]
        self.assertIsNone(backend.check_radio_preconditions("wifi0", False))

    def test_unknown_uuid(self):
        self.run_cmd.side_effect = ["100 (connected)", ""]
        with self.assertRaises(RuntimeError):
            backend.check_radio_preconditions("wifi0", True)

    def test_read_before_disconnect(self):
        (self.dev / "flags").unlink()
        self.run_cmd.side_effect = ["100 (connected)", "abc:wifi0"]
        with self.assertRaises(FileNotFoundError), backend.radio_guard("phy0", (), "wifi0", True):
            self.fail()
        self.assertEqual(self.run_cmd.call_count, 2)

    def test_restore_after_failure(self):
        self.run_cmd.side_effect = ["100 (connected)", "abc:wifi0", "", OSError("down failed"), "", ""]
        with self.assertRaisesRegex(OSError, "down failed"), backend.radio_guard("phy0", (), "wifi0", True):
            self.fail()
        self.assertEqual(self.run_cmd.call_args_list[-2].args, ("ip", "link", "set", "wifi0", "up"))
        self.assertEqual(self.run_cmd.call_args.args, ("nmcli", "connection", "up", "uuid", "abc", "ifname", "wifi0"))

    def test_cleanup_failure_visible(self):
        self.run_cmd.side_effect = ["30", "", subprocess.CalledProcessError(1, "ip")]
        with self.assertRaisesRegex(RuntimeError, "cleanup incomplete"):
            with backend.radio_guard("phy0", (), "wifi0", True):
                pass

    def test_normal_and_interrupted_exit(self):
        for interrupted in (False, True):
            with self.subTest(interrupted=interrupted):
                self.run_cmd.side_effect = ["100 (connected)", "abc:wifi0", "", "", "", ""]
                try:
                    with backend.radio_guard("phy0", (), "wifi0", True):
                        if interrupted:
                            # main() maps SIGTERM to signal.default_int_handler.
                            backend.signal.default_int_handler(backend.signal.SIGTERM, None)
                except KeyboardInterrupt:
                    self.assertTrue(interrupted)
                else:
                    self.assertFalse(interrupted)
                self.assertEqual(self.run_cmd.call_args.args,
                                 ("nmcli", "connection", "up", "uuid", "abc", "ifname", "wifi0"))

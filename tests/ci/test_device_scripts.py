#!/usr/bin/env python3
"""Tests of the scripts in tests/precursor/ with stand-ins for ssh, screen and
the update tool. The "Pi" is a temporary folder; nothing leaves this computer."""
import hashlib
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent.parent / "precursor"
PIN = "a1b2c3d4"
IMAGE = b"made-up image"

STAND_INS = {
    "ssh": """#!/bin/bash
while [ "$1" = -o ]; do shift 2; done
shift
if [ -n "${LOSE:-}" ] && [[ "$*" == *"$LOSE"* ]]; then exit "${LOSE_CODE:-255}"; fi
cd "$HOME" && exec bash -c "$*"
""",
    "scp": """#!/bin/bash
cp "$1" "$HOME/${2#*:~/}"
[ -z "${DAMAGE_COPY:-}" ] || echo more >> "$HOME/${2#*:~/}"
""",
    "lsusb": """#!/bin/bash
echo 'ID 1209:5bf0'
""",
    "screen": """#!/bin/bash
echo "$*" >> "$HOME/screen-calls"
case "$*" in
    -ls)
        printf 'There is a screen on:\\n\\t12.uart\\t(Detached)\\n'
        [ -z "${HOLD_AFTER_COPY:-}" ] || ! ls "$HOME"/xous-flash/xous.img.* > /dev/null 2>&1 ||
            printf '\\t13.sigchat_flash_hold\\t(Detached)\\n' ;;
    -dmS*)
        [ -z "${DAMAGE_AT_LAUNCH:-}" ] || echo more >> "$(ls "$HOME"/xous-flash/xous.img.*)"
        [ -n "${NO_START:-}" ] || "${@:3}" ;;
    *paste*) echo 'injecting key' >> "$HOME/uart-logs/precursor-uart.log" ;;
esac
""",
    "tail": """#!/bin/bash
if [ "$1" = -F ]; then set -- -n +1 "$2"; fi
PATH="${PATH#*:}" exec tail "$@"
""",
    "pgrep": """#!/bin/bash
echo '12 SCREEN -dmS uart -L -Logfile log /dev/ttyAMA0 115200,cs8,-ixon,-ixoff'
""",
    "python3": """#!/bin/bash
case "$1" in
    -*) PATH="${PATH#*:}" exec python3 "$@" ;;
    */peer.py) exec cat > /dev/null ;;
esac
echo "$*" >> "$HOME/update-calls"
echo 'made-up flash output'
""",
}


class DeviceScripts(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name)
        for name in ("bin", "uart-logs", "ci", "xous-flash", "tools", "target/riscv32imac-unknown-xous-elf/release"):
            (self.home / name).mkdir(parents=True)
        for name, text in STAND_INS.items():
            (self.home / "bin" / name).write_text(text)
            (self.home / "bin" / name).chmod(0o755)
        for name in ("xous-flash", "tools"):
            (self.home / name / "usb_update.py").touch()
        (self.home / "target/riscv32imac-unknown-xous-elf/release/xous.img").write_bytes(IMAGE)
        self.pin_file = self.home / "pin"
        self.pin_file.write_text(PIN + "\n")
        self.log = self.home / "uart-logs/precursor-uart.log"

    def run_script(self, name, *args, **env):
        done = subprocess.run(
            ["bash", SCRIPTS / name, *args], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, text=True, timeout=60,
            env={"PATH": f"{self.home}/bin:{os.environ['PATH']}", "HOME": str(self.home), "PI_HOST": "stand-in",
                 "XOUS_CORE_DIR": str(self.home), "EXPECT_SHA256": hashlib.sha256(IMAGE).hexdigest(),
                 "FLASH_LOG": str(self.home / "flash.log"), "POLL_INTERVAL": "0", **env})
        return done.returncode, done.stdout

    def calls(self, name):
        path = self.home / name
        return path.read_text() if path.exists() else ""

    def test_both_flash_scripts_remind_to_save(self):
        for name, command in (("flash-via-pi.sh", "usb_update.py -k xous.img --bounce\n"),
                              ("flash-direct.sh", "release/xous.img --bounce\n")):
            with self.subTest(name):
                code, out = self.run_script(name)
                self.assertEqual(code, 0, out)
                self.assertIn("pddb sync", out)
                self.assertTrue(self.calls("update-calls").endswith(command))

    def test_both_flash_scripts_refuse_a_wrong_image(self):
        image = self.home / "target/riscv32imac-unknown-xous-elf/release/xous.img"
        for name in ("flash-via-pi.sh", "flash-direct.sh"):
            for size, expect, message in ((None, "", "EXPECT_SHA256 must be the full sha256"),
                                          (None, "0" * 64, "hash mismatch"),
                                          (20967424, "0" * 64, "image size 20967424 is not below"),
                                          (0, "0" * 64, "not found")):
                with self.subTest(name, message=message):
                    image.write_bytes(IMAGE)
                    if size:
                        os.truncate(image, size)
                    elif size == 0:
                        image.unlink()
                    code, out = self.run_script(name, EXPECT_SHA256=expect)
                    self.assertEqual(code, 1, out)
                    self.assertIn(message, out)
                    self.assertEqual(self.calls("update-calls"), "")

    def test_no_flash_if_something_changed_after_the_copy(self):
        for name, message in (("DAMAGE_COPY", "hash mismatch: the Pi's copy is"),
                              ("HOLD_AFTER_COPY", "a flash session or a hold is alive"),
                              ("DAMAGE_AT_LAUNCH", "flash session failed to start")):
            with self.subTest(name):
                code, out = self.run_script("flash-via-pi.sh", **{name: "1"})
                self.assertEqual(code, 1, out)
                self.assertIn(message, out)
                self.assertEqual(self.calls("update-calls"), "")
                self.assertEqual(list(self.home.glob("xous-flash/xous.img.*")), [])

    def test_lost_connection_is_not_a_failed_start(self):
        for lose, message in (("screen -dmS", "at the launch; the flash may be running"),
                              ("grep -aq", "after the launch; the flash may be running"),
                              ("; echo '---'", "while waiting for the flash; whether it still runs is not known"),
                              ("grep -ao", "after the flash session ended; its result is not known")):
            with self.subTest(lose):
                code, out = self.run_script("flash-via-pi.sh", LOSE=lose)
                self.assertEqual(code, 1, out)
                self.assertIn(f"ERROR: lost the connection to the Pi {message}", out)
                self.assertNotIn("failed to start", out)
                self.assertNotIn("still running", out)
                self.assertNotIn("continues", out)

    def test_silent_at_the_time_limit_is_not_a_running_flash(self):
        code, out = self.run_script("flash-via-pi.sh", FLASH_TIMEOUT="1", POLL_INTERVAL="0.4", LOSE="; echo '---'")
        self.assertEqual(code, 1, out)
        self.assertIn("whether it still runs is not known", out)
        self.assertNotIn("still running", out)

    def test_missing_session_is_a_failed_start(self):
        code, out = self.run_script("flash-via-pi.sh", NO_START="1")
        self.assertEqual(code, 1, out)
        self.assertIn("ERROR: flash session failed to start", out)
        self.assertEqual(self.calls("update-calls"), "")

    def test_failed_launch_does_not_report_an_old_result(self):
        (self.home / "flash.log").write_text("FLASH_RC=0\n")
        code, out = self.run_script("flash-via-pi.sh", LOSE="screen -dmS", LOSE_CODE="1")
        self.assertEqual(code, 1, out)
        self.assertIn("ERROR: flash session failed to start", out)
        self.assertNotIn("Flash complete", out)
        self.assertEqual(self.calls("update-calls"), "")

    def test_known_result_survives_a_lost_log(self):
        code, out = self.run_script("flash-via-pi.sh", LOSE="tail -30")
        self.assertEqual(code, 0, out)
        self.assertIn("Flash complete (FLASH_RC=0)", out)

    def test_watch_uart_hides_the_pin(self):
        keys = "".join(f"injecting key '{c}'({ord(c):x})\n" for c in PIN)
        self.log.write_text(f"first line\ntyped {PIN}\n{keys}last line\n")
        for env, header in (({}, "==> tailing"), ({"FOLLOW": "0"}, "==> last 200 lines")):
            with self.subTest(header):
                code, out = self.run_script("watch-uart.sh", PIN_FILE=str(self.pin_file), **env)
                self.assertEqual(code, 0, out)
                self.assertIn(header, out)
                self.assertIn("first line\ntyped <PIN>\n", out)
                self.assertEqual(out.count("injecting key '<char>'(xx)\n"), len(PIN))
                self.assertIn("last line", out)

    def test_watch_uart_without_pin_file_shows_nothing(self):
        self.log.write_text(f"typed {PIN}\n")
        code, out = self.run_script("watch-uart.sh", FOLLOW="0")
        self.assertEqual(code, 1, out)
        self.assertIn("export PIN_FILE=", out)
        self.assertNotIn("typed", out.replace("was ever typed", ""))

    def test_no_pin_while_a_stop_file_exists(self):
        self.log.write_text("pddb: Requesting login password\n_|TT|_ROOTKEY.BOOTPW,_|TE|_\n")
        stop = self.home / "ci/stop-device-test"
        stop.touch()
        code, out = self.run_script("inject-pin.sh", "0", str(self.pin_file))
        self.assertEqual(code, 3, out)
        self.assertIn("there was a stop", out)
        self.assertNotIn("paste", self.calls("screen-calls"))
        self.assertEqual(self.run_script("inject-pin.sh", "--state", "0", PIN_FILE="/dev/null"), (0, "prompt\n"))
        stop.unlink()
        code, out = self.run_script("inject-pin.sh", "0", str(self.pin_file))
        self.assertEqual(code, 0, out)
        self.assertIn("paste", self.calls("screen-calls"))

    def test_no_flash_compares_the_build_time(self):
        built, other = "Sat, 26 Dec 2026 21:20:28 +0100", "Fri, 25 Dec 2026 10:00:00 +0100"
        image = f"made-up {built} image".encode()
        (self.home / "xous-flash/xous.img").write_bytes(image)
        sha = hashlib.sha256(image).hexdigest()
        unknown = "Which image runs is not known"
        for runs, expect, passes in ((built, sha, True), (other, sha, False), (other, "", True)):
            with self.subTest(runs=runs, expect=expect):
                self.log.write_text(
                    f"Signature check passed\nINFO:xous_ticktimer: Built on {runs} (services/main.rs:32)\n"
                    "pddb: Requesting login password\n_|TT|_ROOTKEY.BOOTPW,_|TE|_\nsigchat/clock: question open\n")
                code, out = self.run_script("device-test.sh", "--no-flash", PIN_FILE=str(self.pin_file),
                                            EXPECT_SHA256=expect, TMPDIR=str(self.home))
                self.assertEqual(code, 1, out)
                self.assertIn("PASS preflight", out)
                self.assertIn("PASS boot" if passes else "FAIL boot: the image that runs does not have", out)
                self.assertEqual("FAIL unlock: sigchat asks about the clock" in out, passes, out)
                self.assertEqual(unknown in out, not expect, out)
                self.assertNotIn("paste", self.calls("screen-calls"))
                self.assertEqual(self.calls("update-calls"), "")

    def test_enter_does_not_close_the_main_menu(self):
        (self.home / "bin/python3").unlink()
        centre = "injecting key '∴'(2234)\n"
        opened = centre + "INFO:gam::contexts: allow_mainmenu: true\n"
        for name, text, menu, select in (("no menu yet", "", 0, 1),
                                         ("open", opened, 1, 0),
                                         ("two times Enter", opened + "injecting key '\r'(d)\n" * 2, 1, 0),
                                         ("one choice", opened + centre, 1, 0),
                                         ("two choices", opened + centre * 2, 0, 1),
                                         ("not known to have opened", centre, 1, 1)):
            with self.subTest(name):
                self.log.write_text("Signature check passed\n" + text)
                for word, expected in (("menu", menu), ("select", select)):
                    code, out = self.run_script("serial.sh", "check", word, STOP_FROM="0", PIN_FILE=str(self.pin_file))
                    self.assertEqual(code, expected, f"check {word}: {out}")


if __name__ == "__main__":
    unittest.main()

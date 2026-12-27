#!/usr/bin/env python3
"""The tests of marks.py, on made-up logs. usage: marks_test.py"""
import os
import subprocess
import unittest

HERE = os.path.dirname(os.path.realpath(__file__))
SEND = ["enter", "row", "handed", "taken", "returned", "shown", "saved", "receipt"]
RECV = ["frame", "opened", "passed", "app", "row"]


def line(moment, ts, t):
    return "INFO:xous_net_bridge::timing: perf/mark: %s ts=%s t=%s (crates/xous-net-bridge/src/timing.rs:12)\n" % (
        moment, ts, t)


def lines(side, moments, ts, times):
    return [line("%s-%s" % (side, moment), ts, t) for moment, t in zip(moments, times)]


def run(log, *command):
    text = "".join(log)
    if command:
        text = subprocess.run(command, input=text, env=dict(os.environ, PIN_FILE="/dev/null"),
                              capture_output=True, text=True, check=True).stdout
    return subprocess.run(["python3", os.path.join(HERE, "marks.py")], input=text, capture_output=True, text=True)


def table(result, side):
    for block in result.stdout.split("\n\n"):
        rows = [row.split("\t") for row in block.splitlines()]
        if rows and rows[0][0] == side:
            return rows
    return None


class Marks(unittest.TestCase):
    first = lines("send", SEND, 1700000000001, [1000, 1030, 1040, 1100, 2900, 3000, 3050, 4000])
    second = lines("send", SEND, 1700000000002, [9000, 9050, 9060, 9160, 11160, 11300, 11360, 12000])
    third = lines("recv", RECV, 1700000000003, [20000, 21000, 21010, 21020, 21100])
    fourth = lines("recv", RECV, 1700000000004, [30000, 33000, 33030, 33050, 33150])

    def test_two_sends_and_two_receives(self):
        log = ["INFO:sigchat: got sigchat rawkeys (crates/sigchat/main.rs:1)\n"]
        log += self.first + self.second + self.third + self.fourth
        for command in [(), (os.path.join(HERE, "mask.sh"),)]:
            result = run(log, *command)
            self.assertEqual((result.returncode, result.stderr), (0, ""))
            self.assertEqual(table(result, "send"), [
                ["send"] + SEND[1:],
                ["1700000000001", "30", "10", "60", "1800", "100", "50", "950"],
                ["1700000000002", "50", "10", "100", "2000", "140", "60", "640"],
                ["median", "30", "10", "60", "1800", "100", "50", "640"],
                ["count", "2", "2", "2", "2", "2", "2", "2"],
            ])
            self.assertEqual(table(result, "recv"), [
                ["recv"] + RECV[1:],
                ["1700000000003", "1000", "10", "10", "80"],
                ["1700000000004", "3000", "30", "20", "100"],
                ["median", "1000", "10", "10", "80"],
                ["count", "2", "2", "2", "2"],
            ])

    def test_the_order_of_the_lines_does_not_matter(self):
        self.assertEqual(run(self.third[::-1] + self.first[::-1]).stdout, run(self.third + self.first).stdout)

    def test_a_missing_moment_leaves_out_the_steps_on_both_sides(self):
        rows = table(run(self.first[:3] + self.first[4:] + self.second), "send")
        self.assertEqual(rows[1], ["1700000000001", "30", "10", "-", "-", "100", "50", "950"])
        self.assertEqual(rows[-1], ["count", "2", "2", "1", "1", "2", "2", "2"])

    def test_masked_and_cut_lines_are_skipped_and_counted(self):
        masked = line("send-returned", 1700000000001, "<PIN>")
        cut = line("send-shown", 1700000000001, 3000)
        for broken in [cut[: cut.index(" (")] + "\n", cut[: cut.index("00 (")] + "\n", cut[: cut.index(" t=")] + "\n"]:
            result = run(self.first[:4] + [masked, broken] + self.first[6:])
            self.assertEqual(table(result, "send")[1], ["1700000000001", "30", "10", "60", "-", "-", "-", "950"])
            self.assertEqual(result.stderr, "marks: 2 lines cut, masked or not understood\n")

    def test_a_frame_without_a_message_is_left_out(self):
        receipt = line("recv-frame", 1700000000009, 25000)
        self.assertEqual(run([receipt] + self.third).stdout, run(self.third).stdout)
        result = run([receipt])
        self.assertEqual((result.returncode, result.stdout), (1, ""))

    def test_no_step_goes_across_a_restart_of_the_clock(self):
        late = [line("send-receipt", 1700000000002, 11999)]
        after = lines("send", SEND, 1700000000005, [12100, 12130, 12140, 12200, 12900, 13000, 13050, 14000])
        old = lines("send", SEND, 1700000000002, [89000, 89050, 89060, 89160, 91160, 91300, 91360])
        result = run(old + late + after)
        rows = table(result, "send")
        self.assertEqual(rows[1], ["1700000000002", "50", "10", "100", "2000", "140", "60", "-"])
        self.assertEqual(rows[-1], ["count", "2", "2", "2", "2", "2", "2", "1"])
        self.assertEqual(len(rows), 5)
        self.assertEqual(result.stderr, "marks: the clock fell 1 times by over a minute, taken as restarts\n")

    def test_a_frame_that_comes_twice_is_counted_from_the_first_and_named(self):
        frames = [line("recv-frame", 1700000000003, t) for t in (1000, 91000)]
        result = run(frames + [line("recv-opened", 1700000000003, 92000)])
        self.assertEqual(table(result, "recv")[1], ["1700000000003", "91000", "-", "-", "-"])
        self.assertEqual(result.stderr, "marks: 1 lines repeat a moment of a message, the earliest counts\n")


if __name__ == "__main__":
    unittest.main()

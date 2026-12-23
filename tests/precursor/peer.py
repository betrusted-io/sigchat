#!/usr/bin/env python3
"""usage: peer.py < requests    (test_env is read from TEST_ENV, default tests/hosted/test_env)

The account TEST_PEER_NUMBER over signal-cli, writing to TEST_DEVICE_NUMBER. Prints "ready", then answers one request a line:
  send <text>                   sent ts=<timestamp>
  expect <timestamp> <seconds>  got ts=<timestamp> copies=<n> device=<n> text=<text>, or none
  log                           msg ts=<timestamp> device=<n> at=<ms since boot> text=<text>, in order of arrival; then end
  quit
A request that fails is answered with "error <reason>". Exit 2: not set up, or signal-cli is gone.
"""
import json
import os
import re
import select
import signal
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.realpath(__file__))
ANSWER_SECONDS = 120


class Gone(Exception):
    pass


class Failed(Exception):
    pass


def number(name, path):
    found = []
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            match = re.fullmatch(r"\s*(?:export\s+)?%s=(['\"]?)(\+[0-9]{7,15})\1\s*" % name, line)
            if match:
                found.append(match.group(2))
    if len(found) != 1:
        raise Gone("test_env does not have exactly one %s" % name)
    return found[0]


class Lines:
    def __init__(self, descriptor):
        self.descriptor = descriptor
        self.buffered = b""
        self.ended = False

    def read(self):
        chunk = os.read(self.descriptor, 65536)
        self.ended = not chunk
        *lines, self.buffered = (self.buffered + chunk).split(b"\n")
        return [line.decode("utf-8", "replace") for line in lines]


class Peer:
    def __init__(self, own, device):
        self.own = own
        self.device_account = device
        self.device_uuid = None
        self.messages = []
        self.answers = {}
        self.last_id = 0
        self.mask = subprocess.Popen([os.path.join(HERE, "mask.sh")], stdin=subprocess.PIPE,
                                     stdout=sys.stderr)
        self.cli = subprocess.Popen(["signal-cli", "jsonRpc", "--receive-mode=manual"], stdin=subprocess.PIPE,
                                    stdout=subprocess.PIPE, stderr=self.mask.stdin)
        self.mask.stdin.close()
        self.output = Lines(self.cli.stdout.fileno())

    def pump(self, seconds):
        if not select.select([self.output.descriptor], [], [], max(0, seconds))[0]:
            return
        for line in self.output.read():
            if not line.strip():
                continue
            try:
                message = json.loads(line)
            except ValueError:
                raise Gone("signal-cli wrote something that is not JSON") from None
            if message.get("method") == "receive":
                self.receive(message["params"].get("result") or {})
            elif message.get("id") is not None:
                self.answers[message["id"]] = message
        if self.output.ended:
            raise Gone("signal-cli has ended")

    def receive(self, result):
        envelope = result.get("envelope") or {}
        data = envelope.get("dataMessage") or {}
        known = {self.device_account, self.device_uuid} - {None}
        if not known & {envelope.get("source"), envelope.get("sourceNumber"), envelope.get("sourceUuid")}:
            return
        if data.get("message") is None or data.get("groupInfo"):
            return
        self.messages.append({"ts": data["timestamp"], "device": envelope.get("sourceDevice"),
                              "at": int(time.clock_gettime(time.CLOCK_BOOTTIME) * 1000), "text": data["message"]})

    def call(self, method, **params):
        self.last_id += 1
        request = {"jsonrpc": "2.0", "id": self.last_id, "method": method, "params": params}
        try:
            self.cli.stdin.write((json.dumps(request) + "\n").encode())
            self.cli.stdin.flush()
        except BrokenPipeError:
            raise Gone("signal-cli has ended") from None
        end = time.monotonic() + ANSWER_SECONDS
        while self.last_id not in self.answers:
            if time.monotonic() > end:
                raise Failed("no-answer")
            self.pump(1)
        answer = self.answers.pop(self.last_id)
        if "error" in answer:
            raise Failed("refused")
        return answer["result"]

    def set_up(self):
        if self.own not in [account["number"] for account in self.call("listAccounts")]:
            raise Gone("the peer is not an account of this machine")
        self.call("subscribeReceive", account=self.own)

    def send(self, text):
        if not re.fullmatch(r"[ -~]+", text):
            raise Failed("text")
        answer = self.call("send", account=self.own, recipient=[self.device_account], message=text)
        for result in answer.get("results") or []:
            if result.get("type") != "SUCCESS":
                raise Failed("not-delivered-to-server")
            self.device_uuid = (result.get("recipientAddress") or {}).get("uuid") or self.device_uuid
        return "sent ts=%d" % answer["timestamp"]

    def expect(self, stamp, seconds):
        end = time.monotonic() + seconds
        while True:
            copies = [m for m in self.messages if m["ts"] == stamp]
            if copies:
                return "got ts=%d copies=%d device=%s text=%s" % (
                    stamp, len(copies), copies[0]["device"], one_line(copies[0]["text"]))
            left = end - time.monotonic()
            if left <= 0:
                return "none"
            self.pump(min(left, 1))

    def answer(self, request):
        word, _, rest = request.partition(" ")
        if word == "send":
            return self.send(rest)
        match = re.fullmatch(r"expect ([0-9]{13}) ([0-9]{1,5})", request)
        if match:
            return self.expect(int(match.group(1)), int(match.group(2)))
        if request == "log":
            self.pump(0)
            return "\n".join(["msg ts=%d device=%s at=%d text=%s" % (m["ts"], m["device"], m["at"], one_line(m["text"]))
                              for m in self.messages] + ["end"])
        raise Failed("request")

    def serve(self):
        requests = Lines(0)
        while not requests.ended:
            ready = select.select([0, self.output.descriptor], [], [])[0]
            if self.output.descriptor in ready:
                self.pump(0)
            if 0 not in ready:
                continue
            for request in requests.read():
                if request == "quit":
                    return
                try:
                    say(self.answer(request))
                except Failed as failure:
                    say("error %s" % failure)

    def stop(self):
        try:
            self.cli.stdin.close()
        except BrokenPipeError:
            pass
        for end in (self.cli.terminate, self.cli.kill):
            try:
                self.cli.wait(10)
                break
            except subprocess.TimeoutExpired:
                end()
        self.cli.wait()
        self.mask.wait()


def one_line(text):
    return text.replace("\\", "\\\\").replace("\n", "\\n").replace("\r", "\\r")


def say(text):
    print(text, flush=True)


def main():
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(2))
    path = os.environ.get("TEST_ENV") or os.path.join(HERE, "..", "hosted", "test_env")
    peer = None
    try:
        own, device = number("TEST_PEER_NUMBER", path), number("TEST_DEVICE_NUMBER", path)
        if own == device:
            raise Gone("the peer and the device have the same number")
        peer = Peer(own, device)
        peer.set_up()
        say("ready")
        peer.serve()
    except (Gone, Failed, OSError) as failure:
        reason = failure.strerror if isinstance(failure, OSError) else failure
        print("peer: %s" % reason, file=sys.stderr)
        return 2
    finally:
        if peer is not None:
            peer.stop()
    return 0


if __name__ == "__main__":
    sys.exit(main())

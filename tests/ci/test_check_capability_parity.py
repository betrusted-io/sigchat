#!/usr/bin/env python3
"""Tests of check_capability_parity.py on made-up sources, without network."""
import io
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest import mock

import check_capability_parity as parity

NEEDED = ("NEEDED", "neededThing", "ALL_DEVICES", "true")
OPTIONAL = ("OPTIONAL", "optionalThing", "ANY_DEVICE", "false")


def java(*entries):
    lines = [f'  {const}("{name}", AccountCapabilityMode.{mode}, AccountCapabilityVisibility.SELF, {flags})'
             for const, name, mode, flags in entries]
    return "public enum DeviceCapability {\n" + ",\n".join(lines) + ";\n}\n"


def rust(struct, **fields):
    declared = "".join(f"    pub {name}: bool,\n" for name in fields)
    defaults = "".join(f"            {name}: {str(value).lower()},\n" for name, value in fields.items())
    return (f"pub struct {struct} {{\n{declared}}}\n\n"
            f"impl Default for {struct} {{\n    fn default() -> Self {{\n"
            f"        Self {{\n{defaults}        }}\n    }}\n}}\n")


LINK = rust("LinkCapabilities", needed_thing=True)
DEVICE = rust("DeviceCapabilities", needed_thing=False, optional_thing=False)


def run(urlopen):
    out = io.StringIO()
    with mock.patch("urllib.request.urlopen", urlopen), redirect_stdout(out), redirect_stderr(out):
        try:
            parity.main()
            code = 0
        except SystemExit as e:
            code = e.code
    return code, out.getvalue().splitlines()


def check(server, link=LINK, device=DEVICE):
    def urlopen(url, timeout):
        body = {"DeviceCapability.java": server, "linking.rs": link, "account.rs": device}
        return io.BytesIO(body[url.rsplit("/", 1)[1]].encode())
    return run(urlopen)


def marked(lines, level):
    return [line for line in lines if line.startswith(f"::{level}::")]


class CapabilityParity(unittest.TestCase):
    def test_equal_lists_pass_without_a_mark(self):
        code, lines = check(java(NEEDED, OPTIONAL))
        self.assertEqual(code, 0)
        self.assertEqual(marked(lines, "warning") + marked(lines, "error"), [])

    def test_warnings_alone_pass_and_each_is_shown(self):
        code, lines = check(
            java(NEEDED, ("NEW", "newThing", "ALL_DEVICES", "false")),
            link=rust("LinkCapabilities", needed_thing=True, old_link=True))
        self.assertEqual(code, 0)
        warnings = marked(lines, "warning")
        self.assertEqual(len(warnings), 3)
        for name, line in zip(("newThing", "optionalThing", "oldLink"), warnings):
            self.assertIn(f"'{name}'", line)
        self.assertEqual(marked(lines, "error"), [])

    def test_a_required_capability_that_is_not_declared_fails(self):
        code, lines = check(java(NEEDED, OPTIONAL, ("NEW", "newThing", "ALL_DEVICES", "true")))
        self.assertEqual(code, 1)
        errors = marked(lines, "error")
        self.assertEqual(len(errors), 1)
        self.assertIn("'newThing'", errors[0])
        self.assertEqual(len(marked(lines, "warning")), 1)

    def test_a_capability_required_for_new_devices_fails(self):
        code, lines = check(java(NEEDED, OPTIONAL, ("NEW", "newThing", "ALL_DEVICES", "false, true")))
        self.assertEqual(code, 1)
        self.assertEqual(len(marked(lines, "error")), 1)

    def test_a_required_capability_that_is_declared_false_fails(self):
        code, lines = check(java(NEEDED, OPTIONAL), link=rust("LinkCapabilities", needed_thing=False))
        self.assertEqual(code, 1)
        self.assertEqual(len(marked(lines, "error")), 1)

    def test_a_capability_the_server_always_assumes_is_not_required(self):
        code, lines = check(java(NEEDED, OPTIONAL, ("OLD", "oldThing", "ALWAYS_CAPABLE", "true")))
        self.assertEqual(code, 0)
        self.assertEqual(len(marked(lines, "warning")), 1)
        self.assertEqual(marked(lines, "error"), [])

    def test_sources_that_cannot_be_read_are_an_error(self):
        good = java(NEEDED, OPTIONAL)
        for name, sources in {
            "empty": ("",),
            "no entries": ("<html>moved</html>",),
            "an entry of a new shape": (good.replace("SELF, true)", "SELF, true, 2)"),),
            "an entry over several lines": (good.replace('NEEDED("', 'NEEDED(\n      "'),),
            "two entries on one line": (good.replace(",\n", ", "),),
            "a name that is not in quotes": (good.replace('"neededThing"', "Names.NEEDED"),),
            "no link struct": (good, "// moved\n"),
            "no device struct": (good, LINK, "// moved\n"),
            "no default": (good, LINK.split("impl")[0]),
            "a field without a default": (good, LINK.replace("needed_thing: true", "..other()")),
        }.items():
            with self.subTest(name):
                code, lines = check(*sources)
                self.assertEqual(code, 2)
                self.assertEqual(len(marked(lines, "error")), 1)

    def test_a_failed_fetch_is_an_error(self):
        code, lines = run(mock.Mock(side_effect=OSError("no route")))
        self.assertEqual(code, 2)
        errors = marked(lines, "error")
        self.assertEqual(len(errors), 1)
        self.assertIn("no route", errors[0])


if __name__ == "__main__":
    unittest.main()

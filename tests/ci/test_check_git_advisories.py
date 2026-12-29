#!/usr/bin/env python3
import io
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

import check_git_advisories as advisories

GIT = "git+https://example.org/repo?rev=1#1"
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
RING_FORK = 'exception = []\n[[fork]]\npackage = "ring 0.17.7"\ncommit = "1"\noriginal = "ring 0.17.7"\n'


class GitAdvisories(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.entries = "fork = []\nexception = []\n"

    def advisory(self, id, name, patched, extra=""):
        path = self.home / "advisory-dbs" / "advisory-db-1" / "crates" / name / f"{id}.md"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f'```toml\n[advisory]\nid = "{id}"\npackage = "{name}"\n{extra}\n'
                        f"[versions]\npatched = {patched}\n```\n\n# Title\n")

    def run_check(self, *packages):
        lock = self.home / "Cargo.lock"
        lock.write_text("".join(f'[[package]]\nname = "{n}"\nversion = "{v}"\nsource = "{s}"\n'
                                for n, v, s in packages))
        entries = self.home / "git_advisories.toml"
        entries.write_text(self.entries)
        out = io.StringIO()
        with mock.patch.dict("os.environ", CARGO_HOME=str(self.home)), \
                mock.patch.object(advisories, "LIST", entries), \
                mock.patch("sys.argv", ["check", str(lock)]), redirect_stdout(out):
            return advisories.main(), out.getvalue()

    def test_an_unsound_version_fails_and_the_next_passes(self):
        self.advisory("RUSTSEC-2026-0221", "event-listener", '[">= 5.4.2"]', 'informational = "unsound"')
        code, out = self.run_check(("event-listener", "5.4.1", GIT))
        self.assertEqual(code, 1)
        self.assertIn("FAIL RUSTSEC-2026-0221 (unsound) in event-listener 5.4.1", out)
        self.assertEqual(self.run_check(("event-listener", "5.4.2", GIT))[0], 0)

    def test_a_withdrawn_advisory_is_skipped(self):
        self.advisory("RUSTSEC-1", "ring", "[]", 'withdrawn = "2025-02-22"')
        self.assertEqual(self.run_check(("ring", "0.17.7", GIT))[0], 0)

    def test_a_registry_package_is_left_to_cargo_deny(self):
        self.advisory("RUSTSEC-1", "ring", "[]")
        self.assertEqual(self.run_check(("ring", "0.17.7", REGISTRY), ("other", "1.0.0", GIT))[0], 0)

    def test_a_fork_is_compared_by_its_original(self):
        self.advisory("RUSTSEC-1", "original", '[">= 4.1.3"]')
        self.entries = 'exception = []\n[[fork]]\npackage = "renamed 4.1.3"\ncommit = "1"\noriginal = "original 4.1.2"\n'
        code, out = self.run_check(("renamed", "4.1.3", GIT))
        self.assertEqual(code, 1)
        self.assertIn("renamed 4.1.3 (based on original 4.1.2)", out)

    def test_an_exception_passes_with_its_reason(self):
        self.advisory("RUSTSEC-1", "ring", "[]")
        self.entries = 'fork = []\n[[exception]]\nid = "RUSTSEC-1"\nreason = "not reached"\n'
        code, out = self.run_check(("ring", "0.17.7", GIT))
        self.assertEqual(code, 0)
        self.assertIn("allowed RUSTSEC-1 (vulnerability) in ring 0.17.7: not reached", out)

    def test_a_fork_entry_left_behind_by_an_update_fails(self):
        self.advisory("RUSTSEC-1", "ring", '[">= 0.17.7"]')
        self.entries = RING_FORK
        code, out = self.run_check(("ring", "0.17.8", GIT))
        self.assertEqual(code, 1)
        self.assertIn("FAIL ring 0.17.7 is a fork at 1 in git_advisories.toml", out)
        self.assertIn("has it at no commit", out)

    def test_a_fork_at_another_commit_fails(self):
        self.advisory("RUSTSEC-1", "ring", '[">= 0.17.7"]')
        self.entries = RING_FORK
        other = GIT.replace("#1", "#2")
        self.assertEqual(self.run_check(("ring", "0.17.7", GIT))[0], 0)
        for sources, commits in [([other], "2"), ([GIT, other], "1 and 2")]:
            code, out = self.run_check(*(("ring", "0.17.7", source) for source in sources))
            self.assertEqual(code, 1)
            self.assertIn(f"has it at {commits};", out)

    def test_no_database_fails_with_a_message(self):
        code, out = self.run_check(("ring", "0.17.7", GIT))
        self.assertEqual(code, 2)
        self.assertIn("no advisory database", out)

    def test_a_lock_file_without_git_packages_fails(self):
        self.advisory("RUSTSEC-1", "ring", "[]")
        code, out = self.run_check(("ring", "0.17.7", REGISTRY))
        self.assertEqual(code, 2)
        self.assertIn("no git packages", out)

    def test_a_requirement_it_cannot_read_fails(self):
        self.advisory("RUSTSEC-1", "ring", '["~ 0.17.7"]')
        code, out = self.run_check(("ring", "0.17.7", GIT))
        self.assertEqual(code, 2)
        self.assertIn("cannot read the requirement", out)

    def test_requirements(self):
        for version, requirement, expected in [
            ("4.1.3", ">= 4.1.3", True),
            ("4.1.10", "< 4.1.9", False),
            ("0.17.7", ">= 0.17", True),
            ("1.2.9", "^1.2.3", True),
            ("0.3.0", "0.2.5", False),
            ("0.2.6", "=0.2.6", True),
            ("0.2.7", "> 0.2.5, < 0.2.7", False),
            ("0.8.0-dev", ">= 0.7.0", False),
            ("0.8.0-rc.10", ">= 0.8.0-rc.9", True),
            ("0.8.0-rc.1", ">= 0.8.0", False),
        ]:
            with self.subTest(version=version, requirement=requirement):
                parsed = advisories.parse_version(version)
                self.assertEqual(advisories.matches(parsed, requirement), expected)


if __name__ == "__main__":
    unittest.main()

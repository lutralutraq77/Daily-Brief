"""Regressions: lost retries, overwritten settings, escaped errors, stalls."""
import datetime as dt
import http.client
import io
import json
import sys
import tempfile
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
import dailybrief as db
import netlib
import sources as S


class TempHome(unittest.TestCase):
    """Point dailybrief at a throwaway directory, never the live one."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        for name, value in {
            "BASE": self.home,
            "CONFIG_PATH": self.home / "config.json",
            "BRIEFS_DIR": self.home / "briefs",
            "LATEST_HTML": self.home / "briefs" / "latest.html",
            "STATE_PATH": self.home / "state.json",
            "LOGS_DIR": self.home,
            "LOG_PATH": self.home / "test.log",
        }.items():
            self.patch(db, name, value)
        self.patch(sys, "stdout", io.StringIO())

    def patch(self, target, name, value):
        p = patch.object(target, name, value)
        p.start()
        self.addCleanup(p.stop)


class RetryTests(TempHome):
    def setUp(self):
        super().setUp()
        db.CONFIG_PATH.write_text('{"toast": false}', "utf-8")
        self.status = S.FAILED
        self.calls = 0

        def generate(cfg, today):
            self.calls += 1
            if self.status == "crash":
                raise RuntimeError("boom")
            secs = {"tech": S.Section("tech", self.status, data=[], reason="x")}
            return "TLDR: x.", {"engine": "local"}, secs, []

        self.patch(db, "generate", generate)

    def run_unforced(self):
        return db.cmd_run(SimpleNamespace(force=False, open=False))

    def check_retried_until_good(self):
        self.run_unforced()
        self.run_unforced()
        self.assertEqual(self.calls, 2)
        self.status = S.EMPTY
        self.run_unforced()
        self.run_unforced()
        self.assertEqual(self.calls, 3)

    def test_nothing_fetched_is_retried(self):
        self.check_retried_until_good()

    def test_failed_run_is_retried(self):
        self.status = "crash"
        self.check_retried_until_good()


class ConfigTests(TempHome):
    BROKEN = '{"keep_days": 365,}'

    def test_unreadable_config_is_never_overwritten(self):
        db.CONFIG_PATH.write_text(self.BROKEN, "utf-8")
        name = S.DEFAULT_FEEDS[0]["name"]
        for argv in (["sources", "disable", name], ["setup", "London"]):
            with patch.object(sys, "argv", ["dailybrief", *argv]):
                self.assertEqual(db.main(), 1)
            self.assertEqual(db.CONFIG_PATH.read_text("utf-8"), self.BROKEN)
        with self.assertRaises(db.ConfigError):
            db._save_cfg({})

    def test_retired_sections_are_ignored(self):
        db.CONFIG_PATH.write_text(json.dumps(
            {"sections": ["calendar", "threexthree", "tech"], "feeds": []}), "utf-8")
        self.assertEqual(db.load_config()["sections"], ["tech"])

    def test_example_config_matches_the_defaults(self):
        example = json.loads((ROOT / "config.example.json").read_text("utf-8"))
        self.assertEqual(example["sections"], db.DEFAULT_CONFIG["sections"])
        self.assertIsNone(example["feeds"])


class NetworkTests(unittest.TestCase):
    def fail_with(self, exc):
        class Opener:
            def open(self, *a, **k):
                raise exc
        with patch.object(netlib, "_opener", Opener), patch.object(netlib, "_sleep"):
            with self.assertRaises(netlib.FetchError) as caught:
                netlib.fetch("https://example.com/private-path")
        return str(caught.exception)

    def test_http_client_errors_become_fetch_errors(self):
        self.assertIn("IncompleteRead", self.fail_with(http.client.IncompleteRead(b"")))
        self.assertIn("BadStatusLine", self.fail_with(http.client.BadStatusLine("junk")))
        for exc in (http.client.InvalidURL("bad /private-path"), ValueError("/private-path")):
            self.assertEqual(self.fail_with(exc), "invalid address")


class DeadlineTests(unittest.TestCase):
    def test_a_stalled_collector_does_not_hold_the_run(self):
        with patch.object(S, "tech", lambda *a: time.sleep(10)), \
             patch.object(S, "on_this_day", lambda d: S.Section("onthisday", S.EMPTY)):
            started = time.monotonic()
            out = S.collect({"sections": ["tech", "onthisday"], "feeds": []},
                            dt.date(2026, 1, 1), deadline_s=1)
        self.assertLess(time.monotonic() - started, 5)
        self.assertEqual(out["tech"].status, S.FAILED)
        self.assertIn("deadline", out["tech"].reason)
        self.assertEqual(out["onthisday"].status, S.EMPTY)


if __name__ == "__main__":
    unittest.main(testRunner=unittest.TextTestRunner(stream=sys.__stdout__))

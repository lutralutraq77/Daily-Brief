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
import android_entry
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
    def test_android_reports_an_empty_brief_as_not_ready(self):
        db.BRIEFS_DIR.mkdir()

        def nothing(cfg, today):
            return "x", {"engine": "local"}, {"tech": S.Section("tech", S.FAILED)}, []

        self.patch(db, "generate", nothing)
        self.patch(db, "send_toast", lambda *a, **k: True)
        self.patch(android_entry, "_configured", True)
        result = json.loads(android_entry.run_brief(str(self.home)))
        self.assertFalse(result["ok"])
        self.assertIn("Nothing could be fetched", result["error"])


class LocationTests(TempHome):
    def place(self, label, code="GB"):
        return {"latitude": 1.0, "longitude": 2.0, "label": label, "country_code": code,
                "country": label.split(", ")[-1], "population": 1}

    def test_divisions_match_whole_names(self):
        for label, code, want in (
            ("Sydney, New South Wales, Australia", "AU", ""),
            ("Perth, Scotland, United Kingdom", "GB", "scotland"),
            ("Belfast, Northern Ireland, United Kingdom", "GB", "northern-ireland"),
            ("Cardiff, Wales, United Kingdom", "GB", "england-and-wales"),
        ):
            self.assertEqual(db._uk_division(self.place(label, code)), want, label)

    def test_leaving_the_uk_and_returning(self):
        places = [self.place("Paris, France", "FR"), self.place("York, England, United Kingdom")]
        self.patch(S, "geocode", lambda *a: S.Section(
            "geocode", S.OK, data=places[0], detail={"candidates": places[:1]}))
        args = SimpleNamespace(city="x", country="", postcode="", pick=None,
                               temperature=None, wind=None, clock=None)
        db.cmd_setup(args)
        cfg = db.load_config()
        self.assertEqual(cfg["bank_holiday_division"], "")
        self.assertIn("bankholiday", cfg["sections"])
        with patch.object(S, "bank_holiday") as fetched:
            out = S.collect(dict(cfg, sections=["bankholiday"]), dt.date(2026, 1, 1))
        fetched.assert_not_called()
        self.assertNotIn("bankholiday", out)

        # What an older version left behind: the section taken out while abroad.
        db._save_cfg(dict(cfg, sections=[s for s in cfg["sections"] if s != "bankholiday"]))
        places.pop(0)
        db.cmd_setup(args)
        cfg = db.load_config()
        self.assertEqual(cfg["bank_holiday_division"], "england-and-wales")
        self.assertIn("bankholiday", cfg["sections"])

    def test_android_recovers_from_a_damaged_config(self):
        db.CONFIG_PATH.write_text("{", "utf-8")
        self.patch(android_entry, "_configured", True)
        android_entry.set_location(str(self.home), "Leeds")
        self.assertEqual(json.loads(db.CONFIG_PATH.read_text("utf-8"))["location"]["city"], "Leeds")
        self.assertEqual((self.home / "config.json.bad").read_text("utf-8"), "{")


class TextTests(unittest.TestCase):
    def test_less_than_is_not_markup(self):
        for text in ("Recovery for $k<n$ sources. We show", "Why Vec<T> is fast",
                     "when 0<i and i<b holds"):
            self.assertEqual(netlib.clean_text(text), text)
        self.assertEqual(netlib.clean_text('<p>Hello <a href="x>y">there</a><br/></p>'), "Hello there")
        self.assertEqual(netlib.clean_text('Cut off <a href="https://exa'), "Cut off")
        self.assertEqual(netlib.clean_text('<video controls src="a">Hi</video>'), "Hi")
        self.assertEqual(netlib.clean_text("<details open>Hi</details>"), "Hi")

    def test_odd_dates_and_queries(self):
        self.assertIsNone(netlib.parse_when("0001-01-01T00:00:00+01:00"))
        self.assertEqual(netlib.normalise_link("https://ex.com/view?12345&utm_source=a"),
                         "https://ex.com/view?12345")

    def test_clock_skew_is_per_run(self):
        netlib.reset_clock_check()
        netlib._note_server_date("Mon, 01 Jan 2001 00:00:00 GMT")
        now = dt.datetime.now(dt.timezone.utc).strftime("%a, %d %b %Y %H:%M:%S GMT")
        netlib._note_server_date(now)
        self.assertLess(netlib.clock_skew_minutes(), 1)
        netlib.reset_clock_check()
        self.assertIsNone(netlib.clock_skew_minutes())

    def test_links(self):
        url = "https://en.wikipedia.org/wiki/Mercury_(planet)"
        for text in (f"[Mercury]({url})", f"See {url} today"):
            self.assertIn(f'href="{url}"', db.inline(text))
        self.assertNotIn("href", db.inline("[x](javascript:alert)"))

    def test_removing_every_feed_leaves_none(self):
        self.assertEqual(S.configured_feeds({"feeds": []}), [])
        self.assertTrue(S.configured_feeds({"feeds": None}))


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

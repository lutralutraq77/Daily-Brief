"""Entry points for the Android build.

The APK embeds CPython (Chaquopy) and runs exactly the collectors the desktop
builds run -- sources.py, netlib.py and the HTML composer, byte for
byte. Kotlin owns the things Python has no business doing on Android: the UI,
the schedule, and the notification.

So this module is deliberately thin. It points the app at its data directory,
runs a brief, and hands back JSON the UI can render. Everything it returns is
a fact about what happened, never a guess.
"""

from __future__ import annotations

import datetime as dt
import json
import os
import threading
import traceback
import types

# fileio is a leaf: stdlib only, no import-time state. Deliberately NOT
# platform_shim, which freezes PLATFORM at first import -- importing that here
# would beat configure() to it.
from fileio import write_text_atomic

_configured = False


def configure(home: str) -> str:
    """Point the app at its data directory. Must run before dailybrief imports.

    dailybrief resolves BASE once at import time, so the environment has to be
    right first -- calling this afterwards would silently have no effect.
    """
    global _configured
    os.environ["DAILYBRIEF_HOME"] = home
    os.environ["DAILYBRIEF_PLATFORM"] = "android"
    os.makedirs(home, exist_ok=True)
    _configured = True
    return home


def _app(home: str):
    if not _configured:
        configure(home)
    import dailybrief
    return dailybrief


def _read_config(path: str) -> dict | None:
    """The config as a dict, or None when it is missing or damaged."""
    try:
        with open(path, encoding="utf-8-sig") as fh:
            cfg = json.load(fh)
    except (OSError, ValueError):
        return None
    return cfg if isinstance(cfg, dict) else None


def seed_config(home: str) -> bool:
    """Create an empty config.json if there is not one yet.

    Empty is genuinely enough: load_config() merges DEFAULT_CONFIG underneath,
    so the feeds, sections and units all come from the same defaults the desktop
    builds use. Shipping a copy of config.example.json in the APK would only
    create a second source of truth to drift from.

    Returns True when a config was created, False when one already existed.
    """
    configure(home)
    target = os.path.join(home, "config.json")
    if os.path.exists(target):
        return False
    write_text_atomic(target, json.dumps({"location": {"city": "", "country": ""}}, indent=2))
    return True


def set_location(home: str, city: str, country: str = "") -> str:
    """Set the configured city, clearing any coordinates resolved from the old one."""
    configure(home)
    path = os.path.join(home, "config.json")
    cfg = _read_config(path)
    if cfg is None:
        # Damaged: keep it aside and start clean, or the city could never be set.
        if os.path.exists(path):
            os.replace(path, path + ".bad")
        cfg = {}
    loc = cfg.get("location")
    if not isinstance(loc, dict):
        loc = cfg["location"] = {}
    loc["city"] = city.strip()
    loc["country"] = country.strip()
    # Stale coordinates would quietly win over the new city.
    loc["latitude"] = None
    loc["longitude"] = None
    loc["label"] = ""
    loc["resolved_from"] = ""
    # Atomic: a kill between truncate and write would leave no config at all,
    # and Android kills backgrounded processes at will.
    write_text_atomic(path, json.dumps(cfg, indent=2))
    return json.dumps({"ok": True, "city": loc["city"]})


def status(home: str) -> str:
    """What the UI needs to decide what to show, as JSON."""
    configure(home)
    briefs = os.path.join(home, "briefs")
    latest = os.path.join(briefs, "latest.html")
    cfg = _read_config(os.path.join(home, "config.json"))
    configured = cfg is not None
    location = (cfg or {}).get("location")
    city = (location.get("city") or "") if isinstance(location, dict) else ""
    return json.dumps({
        "configured": configured,
        "city": city,
        "has_brief": os.path.exists(latest),
        "latest": latest if os.path.exists(latest) else "",
        "generated_at": os.path.getmtime(latest) if os.path.exists(latest) else 0,
    })


# The Refresh button runs cmd_run in-process (MainActivity) and BriefWorker runs
# it on its own thread in the SAME Chaquopy interpreter. Two runs share
# briefs/<today>.html, latest.html and state.json.
_RUN_LOCK = threading.Lock()


def run_brief(home: str, force: bool = True) -> str:
    """Generate today's brief. Returns JSON describing what actually happened."""
    try:
        dailybrief = _app(home)
    except Exception:
        return json.dumps({"ok": False, "error": "could not start: " + traceback.format_exc(limit=3)})

    if not _RUN_LOCK.acquire(blocking=False):
        # Busy is a third state: not a brief, and not a failure either.
        return json.dumps({"ok": False, "busy": True,
                           "error": "a brief is already being generated"})
    try:
        args = types.SimpleNamespace(force=force, open=False)
        code = dailybrief.cmd_run(args)
        latest = str(dailybrief.BRIEFS_DIR / "latest.html")
        from previews import load_previews
        # A page was written but every source failed: not a ready brief, and
        # reporting it as one would stop the worker retrying.
        empty = code == 0 and dailybrief._retry_marker(dt.date.today().isoformat()).exists()
        error = {}
        if empty:
            error = {"error": "Nothing could be fetched. Check the connection."}
        elif code != 0:
            error = {"error": _last_error(dailybrief)}
        return json.dumps({
            **error,
            "ok": code == 0 and not empty,
            "previews": load_previews(home) if code == 0 and not empty else {},
            "exit_code": code,
            "latest": latest if os.path.exists(latest) else "",
            # cmd_run only logs a `sections:` line on the success path, so on a
            # failure the newest one in the log belongs to an earlier run --
            # possibly days old. Never present that as this run's result.
            "sections": _last_sections(dailybrief) if code == 0 else "",
        })
    except Exception:
        # A collector crash must reach the user as text, not vanish into logcat.
        return json.dumps({"ok": False, "error": traceback.format_exc(limit=6)})
    finally:
        _RUN_LOCK.release()


def _last_error(dailybrief) -> str:
    try:
        message = dailybrief.read_json(dailybrief.STATE_PATH).get("last_error")
    except (OSError, ValueError):
        message = ""
    return message or "The brief could not be generated."


def _last_sections(dailybrief) -> str:
    """The section summary from the tail of the log, for the UI to show."""
    try:
        lines = dailybrief.LOG_PATH.read_text("utf-8", errors="replace").splitlines()
    except OSError:
        return ""
    for line in reversed(lines):
        if "sections:" in line:
            return line.split("sections:", 1)[1].strip()
    return ""

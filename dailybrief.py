#!/usr/bin/env python3
"""Daily Brief -- generate a briefing with the Claude Code CLI, render it as a
standalone HTML page, and announce it with a Windows toast.

Subcommands
    run           Generate today's brief, write the HTML, fire a toast.
    open          Open the most recent brief in a window.
    toast-test    Fire a sample toast (plumbing check).
    render-last   Re-render the last raw markdown without calling Claude.
    icon          (Re)generate the notification icon.
    status        Print where things stand.

Nothing here needs third-party packages: the markdown renderer, the PNG icon
writer and the toast bridge are all stdlib + PowerShell.
"""

from __future__ import annotations

import argparse
import datetime as dt
import html as htmllib
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import threading
import time
import urllib.parse
import zlib
from pathlib import Path

import platform_shim

# BASE is where the user's data lives, which is not always where the code lives:
# a git checkout keeps them together, a PyInstaller build sits beside the .exe,
# and a packaged Linux install writes to XDG. See platform_shim.app_home().
BASE = platform_shim.app_home()
CONFIG_PATH = BASE / "config.json"
BRIEFS_DIR = BASE / "briefs"
LOGS_DIR = BASE / "logs"
LOG_PATH = LOGS_DIR / "dailybrief.log"
STATE_PATH = BASE / "state.json"
ICON_PATH = BASE / "icon.png"
ICO_PATH = BASE / "icon.ico"
LATEST_HTML = BRIEFS_DIR / "latest.html"

LAUNCH_URI = "dailybrief:open"

# Windows: keep the child process from flashing a console window under pythonw.
CREATE_NO_WINDOW = 0x08000000

DEFAULT_CONFIG = {
    # local  = build the brief from keyless APIs. No credentials, no cost.
    # claude = same data, but Claude writes the prose (needs a signed-in CLI
    #          or ANTHROPIC_API_KEY).
    # auto   = claude if a credential happens to exist, else local.
    "engine": "local",

    # Edit city or postcode and the coordinates re-resolve on the next run.
    # Set latitude/longitude directly (with city and postcode blank) to pin them.
    "location": {
        "city": "",
        "postcode": "",
        "country": "",          # ISO code, e.g. GB, to disambiguate a city name
        "latitude": None,
        "longitude": None,
        "label": "",
        "resolved_from": "",    # internal: what the cached coordinates came from
    },
    "units": {
        "temperature": "celsius",     # celsius | fahrenheit
        "wind": "mph",                # mph | kmh | ms | kn
        "precipitation": "mm",        # mm | inch
        "clock": "24h",               # 24h | 12h
    },
    # A feed section only renders if it is named here, so this list must stay in
    # step with the sections used by DEFAULT_FEEDS -- otherwise a fresh install
    # fetches nothing from them and the brief silently ships without them.
    "sections": ["weather", "science", "climate", "nature", "film", "tech", "paper",
                 "featured", "onthisday", "bankholiday"],
    # Paper of the day: newest arXiv submission in these categories.
    "paper_categories": ["eess.AS", "cs.SD"],
    # News of the day: one story with its standfirst, from a single-story feed.
    "featured_feed": {"name": "Long Read",
                      "url": "https://www.theguardian.com/news/series/the-long-read/rss"},
    "feeds": None,                    # None -> sources.DEFAULT_FEEDS
    "section_titles": {},             # override a section heading, e.g. {"audio": "Audio & DSP"}
    "tech_items": 2,
    "tech_min_points": 100,
    "bank_holiday_division": "england-and-wales",
    "deadline_seconds": 90,

    "claude_path": "auto",
    "model": "sonnet",
    "prompt_file": "prompt.md",
    "tools": [],
    "add_dirs": [],
    "timeout_seconds": 900,
    "max_budget_usd": 1.0,
    "extra_args": [],
    "toast": True,
    "auto_open": False,
    "keep_days": 60,
    "browser": "auto",
    "window_size": "1040,1120",
}

# Appended to whatever the user wrote in prompt.md, so the output is always
# shaped the same way regardless of how the free-form prompt is phrased.
OUTPUT_CONTRACT = """
--- OUTPUT CONTRACT (from the Daily Brief runner, not the user) ---
Respond with GitHub-flavored Markdown and nothing else. Specifically:
- The FIRST line must be exactly `TLDR: <one sentence, at most 110 characters>`.
- Then one blank line, then the brief itself.
- No preamble, no "here is your brief", no sign-off, no follow-up questions.
- Do not wrap the whole response in a code fence.
- Prefer `##` for section headings; keep the whole brief scannable in one screen
  or two. Use bullets over paragraphs. Bold the things that need a decision.
- If a tool call fails or a source is unavailable, say so in one short bullet
  under a `## Gaps` heading rather than guessing or inventing detail.
"""

AUTH_FIX_MD = """
The `claude` CLI on this machine is **not signed in**, so the brief could not be
generated. The desktop app having a session does not help: the CLI keeps its own.

Fix it once, in a normal terminal window (it opens a browser to sign in):

```
claude setup-token
```

Use `setup-token` rather than `claude auth login`. It issues a long-lived token,
which is what an unattended scheduled task needs -- an ordinary login session can
expire and would silently break the morning run.

Check it took, then generate a brief immediately:

```
claude auth status
python "%s" run --force --open
```
"""


class BriefError(Exception):
    """A failure worth explaining properly on the error page."""

    def __init__(self, message: str, markdown: str | None = None):
        super().__init__(message)
        self.markdown = markdown


# ---------------------------------------------------------------- infrastructure


def log(msg: str) -> None:
    LOGS_DIR.mkdir(parents=True, exist_ok=True)
    stamp = dt.datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    line = f"[{stamp}] {msg}\n"
    try:
        if LOG_PATH.exists() and LOG_PATH.stat().st_size > 512 * 1024:
            tail = LOG_PATH.read_text("utf-8", errors="replace").splitlines()[-1500:]
            LOG_PATH.write_text("\n".join(tail) + "\n", "utf-8")
        with LOG_PATH.open("a", encoding="utf-8") as fh:
            fh.write(line)
    except OSError:
        pass
    if sys.stdout is not None:
        try:
            sys.stdout.write(line)
            sys.stdout.flush()
        except (OSError, ValueError):
            pass


def read_json(path: Path) -> dict:
    """Read JSON tolerantly.

    utf-8-sig, not utf-8: Notepad and PowerShell's `Set-Content -Encoding UTF8`
    both write a UTF-8 BOM, and plain utf-8 decoding then fails with
    "Unexpected UTF-8 BOM". That silently threw away the whole config -- exactly
    the kind of edit a person makes by hand.
    """
    data = json.loads(path.read_text("utf-8-sig"))
    if not isinstance(data, dict):
        raise ValueError(f"{path.name} must contain a JSON object")
    return data


# Sections this app used to have. An older config.json may still name them.
RETIRED_SECTIONS = ("calendar", "threexthree")


def load_config() -> dict:
    cfg = dict(DEFAULT_CONFIG)
    if CONFIG_PATH.exists():
        try:
            loaded = read_json(CONFIG_PATH)
        except (OSError, ValueError) as exc:
            log(f"WARN: config.json unreadable ({exc}); USING DEFAULTS -- your settings are ignored")
            return cfg
        # Merge nested blocks so a partial edit keeps the untouched keys.
        for key, value in loaded.items():
            if isinstance(value, dict) and isinstance(cfg.get(key), dict):
                merged = dict(cfg[key])
                merged.update(value)
                cfg[key] = merged
            else:
                cfg[key] = value
        cfg["sections"] = [s for s in (cfg.get("sections") or []) if s not in RETIRED_SECTIONS]
    _adopt_new_default_sections(cfg)
    return cfg


def _adopt_new_default_sections(cfg: dict) -> None:
    """Turn on a section this version added, when the config predates it.

    `_save_cfg` writes the whole merged config, so the first run after `setup`
    freezes `sections` as it looked that day. A section added to DEFAULT_CONFIG
    later would then never render on an existing install -- the brief would keep
    fetching the new feed and silently drop it on the floor, which is the exact
    failure the DEFAULT_FEEDS/sections test guards against for fresh installs.

    Only when `feeds` is untouched, which is what makes this safe: disabling a
    section is `sources disable`, and that materialises `feeds` into the config
    before removing the section. So a config with no `feeds` of its own has
    never had a section deliberately turned off, and anything missing from its
    `sections` is stale rather than declined.
    """
    if cfg.get("feeds") is not None:
        return
    import sources as S

    sections = list(cfg.get("sections") or [])
    if not sections:
        return
    order = list(DEFAULT_CONFIG["sections"])
    added = [s for s in S.feed_sections({}) if s in order and s not in sections]
    if not added:
        return
    for name in added:
        # Positioned where the defaults put it, so Climate lands after Science
        # rather than on the end, past On this day.
        at = next((i for i, s in enumerate(sections)
                   if s in order and order.index(s) > order.index(name)), len(sections))
        sections.insert(at, name)
    cfg["sections"] = sections
    # Stated every run rather than once: nothing is written back, so this is a
    # standing fact about the config on disk, not a one-off migration event.
    log(f"config.json predates the {', '.join(added)} section(s); "
        "rendering them from the defaults")


def save_state(**kw) -> None:
    state = {}
    if STATE_PATH.exists():
        try:
            state = read_json(STATE_PATH)
        except (OSError, ValueError):
            state = {}
    state.update(kw)
    from fileio import write_text_atomic

    try:
        write_text_atomic(STATE_PATH, json.dumps(state, indent=2))
    except OSError:
        pass


def resolve_claude(cfg: dict) -> str | None:
    configured = cfg.get("claude_path", "auto")
    if configured and configured != "auto" and Path(configured).exists():
        return configured
    found = shutil.which("claude")
    if found:
        return found
    for cand in (
        Path.home() / ".local" / "bin" / "claude.exe",
        Path(os.environ.get("LOCALAPPDATA", "")) / "Programs" / "claude" / "claude.exe",
    ):
        if cand.exists():
            return str(cand)
    return None


def check_auth(claude: str) -> tuple[bool, str]:
    """Ask the CLI whether it is signed in. Returns (ok, method)."""
    try:
        proc = subprocess.run(
            [claude, "auth", "status"], capture_output=True, text=True, timeout=60,
            creationflags=CREATE_NO_WINDOW if os.name == "nt" else 0,
        )
        payload = json.loads((proc.stdout or "").strip() or "{}")
        return bool(payload.get("loggedIn")), str(payload.get("authMethod", "unknown"))
    except (OSError, subprocess.SubprocessError, ValueError) as exc:
        # Never block a run on an inconclusive check; let the real call decide.
        log(f"WARN: auth status check inconclusive ({exc})")
        return True, "unknown"


def auth_error() -> BriefError:
    return BriefError(
        "The claude CLI is not signed in. Run `claude setup-token` in a terminal.",
        AUTH_FIX_MD % (BASE / "dailybrief.py"),
    )


# ---------------------------------------------------------------- markdown


_CODE_SPAN = re.compile(r"`([^`\n]+)`")
# Both allow one level of brackets inside a URL, as in Wikipedia titles.
_MD_LINK = re.compile(
    r"\[([^\]]*)\]\(\s*<?((?:[^()\s>]|\([^()\s>]*\))+)>?(?:\s+\"[^\"]*\")?\s*\)")
_BARE_URL = re.compile(r"(?<![\"'>=])\bhttps?://(?:[^\s<>()\[\]]|\([^\s<>()\[\]]*\))+")
_LINK_SCHEMES = ("", "http", "https", "mailto", "dailybrief")


def _safe_href(href: str) -> bool:
    try:
        return urllib.parse.urlsplit(href).scheme.lower() in _LINK_SCHEMES
    except ValueError:
        return False


def _emphasis(text: str) -> str:
    text = re.sub(r"\*\*\*(?=\S)(.+?)(?<=\S)\*\*\*", r"<strong><em>\1</em></strong>", text)
    text = re.sub(r"\*\*(?=\S)(.+?)(?<=\S)\*\*", r"<strong>\1</strong>", text)
    text = re.sub(r"(?<!\*)\*(?=\S)([^*]+?)(?<=\S)\*(?!\*)", r"<em>\1</em>", text)
    text = re.sub(r"(?<![A-Za-z0-9_])_(?=\S)([^_]+?)(?<=\S)_(?![A-Za-z0-9_])", r"<em>\1</em>", text)
    text = re.sub(r"~~(?=\S)(.+?)(?<=\S)~~", r"<del>\1</del>", text)
    return text


def inline(text: str) -> str:
    """Inline markdown -> HTML, with code spans and links stashed so later
    passes cannot corrupt them."""
    codes: list[str] = []
    links: list[tuple[str, str]] = []

    def stash_code(m: re.Match) -> str:
        codes.append(m.group(1))
        return f"\x00C{len(codes) - 1}\x00"

    def stash_link(m: re.Match) -> str:
        if not _safe_href(m.group(2)):
            return m.group(1)          # javascript: and friends stay text
        links.append((m.group(1), m.group(2)))
        return f"\x00L{len(links) - 1}\x00"

    text = _CODE_SPAN.sub(stash_code, text)
    text = _MD_LINK.sub(stash_link, text)
    text = htmllib.escape(text, quote=False)
    # target=_blank matters more than it looks: the brief opens in a chromeless
    # app window with no back button, so a link that navigates in place strands
    # you on the article with no way back to the brief.
    text = _BARE_URL.sub(
        lambda m: f'<a href="{m.group(0)}" target="_blank" rel="noopener noreferrer">{m.group(0)}</a>',
        text,
    )
    text = _emphasis(text)

    def pop_link(m: re.Match) -> str:
        label, href = links[int(m.group(1))]
        label = _emphasis(htmllib.escape(label, quote=False)) or htmllib.escape(href, quote=False)
        return (f'<a href="{htmllib.escape(href, quote=True)}" '
                f'target="_blank" rel="noopener noreferrer">{label}</a>')

    def pop_code(m: re.Match) -> str:
        return f"<code>{htmllib.escape(codes[int(m.group(1))], quote=False)}</code>"

    text = re.sub(r"\x00L(\d+)\x00", pop_link, text)
    text = re.sub(r"\x00C(\d+)\x00", pop_code, text)
    return text


_HEADING = re.compile(r"^(#{1,6})\s+(.*?)\s*#*\s*$")
_HR = re.compile(r"^\s{0,3}([-*_])(?:\s*\1){2,}\s*$")
_ULI = re.compile(r"^(\s*)[-*+]\s+(.*)$")
_OLI = re.compile(r"^(\s*)(\d+)[.)]\s+(.*)$")
_FENCE = re.compile(r"^\s*(```+|~~~+)\s*([A-Za-z0-9_+-]*)\s*$")
_TABLE_SEP = re.compile(r"^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)+\|?\s*$")


def _split_row(line: str) -> list[str]:
    line = line.strip()
    if line.startswith("|"):
        line = line[1:]
    if line.endswith("|"):
        line = line[:-1]
    return [c.strip() for c in line.split("|")]


def markdown_to_html(md: str) -> str:
    lines = md.replace("\r\n", "\n").replace("\r", "\n").split("\n")
    out: list[str] = []
    stack: list[tuple[str, int]] = []  # (tag, indent)
    para: list[str] = []
    quote: list[str] = []
    i = 0

    def close_lists(to_indent: int = -1) -> None:
        while stack and stack[-1][1] > to_indent:
            out.append(f"</li></{stack.pop()[0]}>")

    def flush_para() -> None:
        if para:
            out.append(f"<p>{inline(' '.join(para).strip())}</p>")
            para.clear()

    def flush_quote() -> None:
        if quote:
            out.append(f"<blockquote>{markdown_to_html(chr(10).join(quote))}</blockquote>")
            quote.clear()

    def flush_all(to_indent: int = -1) -> None:
        flush_para()
        flush_quote()
        close_lists(to_indent)

    while i < len(lines):
        line = lines[i]

        fence = _FENCE.match(line)
        if fence:
            flush_all()
            marker, lang = fence.group(1), fence.group(2)
            body: list[str] = []
            i += 1
            while i < len(lines) and not (
                lines[i].strip().startswith(marker[0] * len(marker))
                and set(lines[i].strip()) <= set(marker[0])
            ):
                body.append(lines[i])
                i += 1
            cls = f' class="lang-{htmllib.escape(lang, quote=True)}"' if lang else ""
            code = htmllib.escape("\n".join(body), quote=False)
            out.append(f"<pre><code{cls}>{code}</code></pre>")
            i += 1
            continue

        if not line.strip():
            flush_all()
            i += 1
            continue

        if line.lstrip().startswith(">"):
            flush_para()
            close_lists()
            quote.append(re.sub(r"^\s*>\s?", "", line))
            i += 1
            continue
        flush_quote()

        if _HR.match(line):
            flush_all()
            out.append("<hr>")
            i += 1
            continue

        heading = _HEADING.match(line)
        if heading:
            flush_all()
            level = len(heading.group(1))
            out.append(f"<h{level}>{inline(heading.group(2))}</h{level}>")
            i += 1
            continue

        # GFM table: a header row followed by a |---|---| separator.
        if "|" in line and i + 1 < len(lines) and _TABLE_SEP.match(lines[i + 1]):
            flush_all()
            head = _split_row(line)
            aligns = []
            for cell in _split_row(lines[i + 1]):
                left, right = cell.startswith(":"), cell.endswith(":")
                aligns.append("center" if left and right else "right" if right else "left")
            rows = []
            i += 2
            while i < len(lines) and lines[i].strip() and "|" in lines[i]:
                rows.append(_split_row(lines[i]))
                i += 1
            th = "".join(
                f'<th style="text-align:{aligns[n] if n < len(aligns) else "left"}">{inline(c)}</th>'
                for n, c in enumerate(head)
            )
            body_html = ""
            for row in rows:
                tds = "".join(
                    f'<td style="text-align:{aligns[n] if n < len(aligns) else "left"}">{inline(c)}</td>'
                    for n, c in enumerate(row)
                )
                body_html += f"<tr>{tds}</tr>"
            out.append(
                f'<div class="table-wrap"><table><thead><tr>{th}</tr></thead>'
                f"<tbody>{body_html}</tbody></table></div>"
            )
            continue

        uli, oli = _ULI.match(line), _OLI.match(line)
        if uli or oli:
            flush_para()
            indent = len(((uli or oli).group(1)).expandtabs(4))
            tag = "ul" if uli else "ol"
            content = uli.group(2) if uli else oli.group(3)
            if stack and indent > stack[-1][1]:
                out.append(f"<{tag}>")
                stack.append((tag, indent))
            else:
                close_lists(indent)
                if stack and stack[-1][1] == indent:
                    if stack[-1][0] != tag:
                        out.append(f"</li></{stack.pop()[0]}>")
                        out.append(f"<{tag}>")
                        stack.append((tag, indent))
                    else:
                        out.append("</li>")
                else:
                    out.append(f"<{tag}>")
                    stack.append((tag, indent))
            out.append(f"<li>{inline(content)}")
            i += 1
            continue

        if stack:
            # A plain line under a bullet is a continuation of that bullet.
            out.append(" " + inline(line.strip()))
            i += 1
            continue

        para.append(line.strip())
        i += 1

    flush_all()
    return "\n".join(out)


# ---------------------------------------------------------------- page render


# The visual design is Danny's "Daily Brief HIG" file: an Apple Human Interface
# Guidelines dark layout -- system font stack, a large-title nav bar, and inset
# grouped lists on iOS dark elevation (black base, #2C2C2E grouped content) with
# a periwinkle tint. Every token value below is verbatim from that file.
#
# Canvas artifacts from the design tool -- inline styles on every element, fixed
# text widths -- are deliberately not ported; the values live in classes here so
# one edit changes every instance. Two controls in the mock are not ported
# either, both because nothing behind them exists: the "Edit" nav button (there
# is no editing surface) and the paper card's "Save" pill (nothing saves). A
# control that does nothing is worse than an absent one.
#
# The whole nav bar is desktop-only, and sticky only there.
#
# On Android the app's own chrome already carries the refresh action, and the
# in-page Refresh is an <a href="dailybrief:refresh">, which depends on the
# protocol handler firing from inside a WebView -- that is the one that did not
# reliably regenerate anything, while the app-bar button calls generate()
# directly. So on Android the nav row is dropped rather than left broken, and
# the header stops being sticky: a sticky in-page header under a native app bar
# is two stacked chromes eating the same small screen. The heading and the
# place line stay, because the app bar carries neither.
#
# Desktop has no app chrome at all: the page IS the window, so it keeps both.
_REFRESH_HTML = (
    '<div class="nav-row">'
    '<a class="nav-btn" id="refresh" href="dailybrief:refresh" target="_self" '
    'title="Regenerate today\'s brief">Refresh</a>'
    "</div>"
)
_ANDROID = platform_shim.PLATFORM == "android"
NAV_HTML = "" if _ANDROID else _REFRESH_HTML
NAV_STICKY = "" if _ANDROID else " sticky"

# Section accent dots, from the design's five-colour set. Two sections may share
# a colour, but never two that render next to each other.
SECTION_DOT = {
    "news": "tint", "science": "tint", "climate": "teal", "nature": "orange",
    "film": "pink", "audio": "teal", "sport": "orange", "local": "pink",
    "tech": "indigo",
}

PAGE = """<!doctype html>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<base target="_blank">
<title>{title}</title>
<meta name="generated" content="{generated}">
<style>
/* Deliberately no webfont import. Fetching a font meant a brief built entirely
   from keyless local sources still called out to a Google server every time it
   was opened -- on a phone chosen to avoid exactly that -- and did it on the
   render path, so the text waited on the network to paint. The design asks for
   the system UI font anyway: -apple-system resolves on Apple platforms, and
   system-ui gives Segoe UI on Windows and Roboto on Android at no network cost.
*/
:root {{
  color-scheme: dark;
  /* Apple HIG dark tokens -- every value from the design file. */
  --bg: #1c1c1e;
  --group: #2c2c2e;
  --group-2: #3a3a3c;
  --sep: #48484a;
  --label: #ffffff;
  --label-2: rgba(235,235,245,0.60);
  --label-3: rgba(235,235,245,0.30);
  --tint: #7d7aff;
  --orange: #ffd60a;
  --teal: #66d4cf;
  --indigo: #ff9f0a;
  --pink: #dedcff;
  --font: -apple-system, BlinkMacSystemFont, "SF Pro Text", "Helvetica Neue", system-ui, sans-serif;
  --mono: ui-monospace, "SF Mono", Consolas, monospace;
}}
* {{ box-sizing: border-box; }}
body {{
  margin: 0; background: var(--bg); color: var(--label);
  font-family: var(--font); -webkit-font-smoothing: antialiased;
}}
:focus {{ outline: none; }}
:focus-visible {{ outline: 3px solid var(--tint); outline-offset: 2px; border-radius: 6px; }}
::selection {{ background: rgba(125,122,255,0.35); }}

.app {{ min-height: 100vh; background: var(--bg); display: flex; justify-content: center; }}
/* overflow-wrap must be `anywhere`, not `break-word`: only `anywhere` counts
   towards a track's intrinsic min-content size, so `break-word` would leave the
   grids below exactly as wide as the longest bare URL and fix nothing. */
.col {{ width: 100%; max-width: 430px; padding-bottom: 48px; overflow-wrap: anywhere; }}

/* ---- large-title nav bar ---- */
.nav {{ padding: 8px 16px 10px; border-bottom: 0.5px solid var(--sep); }}
.nav.sticky {{
  position: sticky; top: 0; z-index: 10; background: rgba(28,28,30,0.82);
  backdrop-filter: saturate(180%) blur(20px);
  -webkit-backdrop-filter: saturate(180%) blur(20px);
}}
.nav-row {{ display: flex; align-items: center; justify-content: flex-end; gap: 16px; min-height: 32px; }}
.nav-btn {{ font-size: 17px; letter-spacing: -0.4px; color: var(--tint); cursor: pointer; text-decoration: none; }}
.nav-btn.busy {{ opacity: 0.45; pointer-events: none; }}
.nav h1 {{ margin: 2px 0 0; font-size: 34px; line-height: 41px; font-weight: 700; letter-spacing: 0.37px; }}
.nav p {{ margin: 2px 0 0; font-size: 15px; line-height: 20px; letter-spacing: -0.24px; color: var(--label-2); }}

/* ---- section rhythm ---- */
.stack {{ padding: 0 16px; display: grid; gap: 28px; margin-top: 20px; }}
.stack > section {{ min-width: 0; }}
section > * + * {{ margin-top: 12px; }}
section > h2 + * {{ margin-top: 0; }}
h2 {{
  margin: 0 0 7px 16px; display: flex; align-items: center; gap: 7px;
  font-size: 13px; line-height: 18px; font-weight: 400; letter-spacing: -0.08px;
  text-transform: uppercase; color: var(--label-2);
}}
.dot {{ width: 7px; height: 7px; border-radius: 50%; flex: none; background: var(--tint); }}
.dot-tint {{ background: var(--tint); }}
.dot-teal {{ background: var(--teal); }}
.dot-orange {{ background: var(--orange); }}
.dot-indigo {{ background: var(--indigo); }}
.dot-pink {{ background: var(--pink); }}

/* ---- inset grouped content ---- */
.card {{ background: var(--group); border-radius: 14px; padding: 16px; }}
.list {{ background: var(--group); border-radius: 14px; overflow: hidden; }}
/* minmax(0, 1fr), not 1fr: a 1fr track keeps an automatic minimum of
   min-content, so one unbreakable token (a bare meeting URL) widens the row
   past the viewport and scrolls the whole page sideways. */
.row {{
  position: relative; display: grid; align-items: center; gap: 12px; min-width: 0;
  min-height: 56px; padding: 11px 16px; text-decoration: none; color: var(--label);
}}
.row + .row::before {{
  content: ""; position: absolute; left: 16px; right: 0; top: 0;
  height: 0.5px; background: var(--sep);
}}
a.row:hover {{ background: var(--group-2); }}
.row .t {{ font-size: 17px; line-height: 22px; letter-spacing: -0.4px; text-wrap: pretty; }}
.row .m {{ font-size: 13px; line-height: 17px; letter-spacing: -0.08px; color: var(--label-2); }}
.body {{ display: grid; gap: 1px; min-width: 0; }}
.chev {{ font-size: 17px; color: var(--label-3); }}
.empty {{
  min-height: 44px; grid-template-columns: minmax(0, 1fr);
  font-size: 15px; line-height: 20px; letter-spacing: -0.24px; color: var(--label-2);
}}
/* The iOS grouped-list footer: explanatory text, aligned to the group's text
   inset rather than its edge. */
.note {{ margin: 7px 16px 0; font-size: 13px; line-height: 18px; letter-spacing: -0.08px; color: var(--label-2); }}
.note strong {{ color: var(--label); font-weight: 600; }}
.lede {{ margin: 0; font-size: 16px; line-height: 21px; letter-spacing: -0.24px; color: var(--label-2); text-wrap: pretty; }}
code {{ font-family: var(--mono); font-size: 0.86em; background: var(--group-2); padding: 1.5px 5px; border-radius: 5px; }}

/* ---- weather ---- */
.wx {{ padding: 16px 16px 18px; }}
.wx-top {{ display: flex; align-items: flex-start; justify-content: space-between; gap: 16px; }}
.wx-cond {{ margin: 0 0 2px; font-size: 13px; line-height: 16px; letter-spacing: -0.08px; color: var(--label-2); }}
.wx-now {{ display: flex; align-items: flex-start; gap: 1px; }}
.wx-now .n {{ font-size: 52px; line-height: 52px; font-weight: 200; letter-spacing: -1.5px; }}
.wx-now .u {{ font-size: 20px; line-height: 24px; font-weight: 300; color: var(--label-2); padding-top: 4px; }}
.wx-hl {{ margin: 0; text-align: right; font-size: 15px; line-height: 20px; letter-spacing: -0.24px; color: var(--label-2); max-width: 20ch; }}
.wx-stats {{ display: grid; grid-template-columns: repeat(3, 1fr); gap: 1px; margin-top: 16px; border-top: 0.5px solid var(--sep); padding-top: 14px; }}
.wx-stat {{ display: grid; gap: 2px; min-width: 0; }}
.wx-stat .k {{ font-size: 11px; letter-spacing: 0.06px; text-transform: uppercase; color: var(--label-3); }}
.wx-stat .v {{ font-size: 17px; letter-spacing: -0.4px; overflow-wrap: normal; }}
.nb {{ white-space: nowrap; }}

/* ---- story rows ---- */
.story {{ grid-template-columns: minmax(0, 1fr) auto; }}
/* ---- feature cards ---- */
.kicker {{ margin: 0 0 6px; font-size: 12px; line-height: 16px; color: var(--tint); font-variant-numeric: tabular-nums; }}
.card-title {{ display: block; font-size: 20px; line-height: 25px; font-weight: 600; letter-spacing: -0.45px; color: var(--label); text-decoration: none; text-wrap: pretty; }}
a.card-title:hover {{ color: var(--tint); }}
.card-body {{ margin: 8px 0 0; font-size: 15px; line-height: 21px; letter-spacing: -0.24px; color: var(--label-2); text-wrap: pretty; }}
.actions {{ display: flex; align-items: center; gap: 10px; margin-top: 14px; }}
.pill {{
  display: inline-flex; align-items: center; justify-content: center; height: 34px;
  padding: 0 16px; border-radius: 17px; background: var(--tint); color: #fff;
  font-size: 15px; font-weight: 600; letter-spacing: -0.24px; text-decoration: none; flex: none;
}}
.pill:hover {{ filter: brightness(0.92); }}
.byline {{ margin-left: auto; text-align: right; font-size: 12px; line-height: 16px; color: var(--label-3); }}

/* ---- on this day ---- */
.otd {{ background: var(--pink); border-radius: 14px; padding: 16px; }}
.otd p {{ margin: 0; font-size: 16px; line-height: 22px; letter-spacing: -0.31px; color: #1e1c4d; text-wrap: pretty; }}
.otd .yr {{ font-weight: 600; }}

/* ---- notices and status ---- */
.notice {{
  display: grid; grid-template-columns: auto minmax(0, 1fr); gap: 10px; align-items: start;
  background: var(--group); border-radius: 14px; padding: 14px 16px;
  font-size: 15px; line-height: 20px; letter-spacing: -0.24px;
}}
.notice .dot {{ background: var(--orange); margin-top: 6px; }}
.status {{ margin: 0; text-align: center; font-size: 13px; line-height: 18px; letter-spacing: -0.08px; color: var(--label-3); }}
/* A failed source must not read as quietly as a healthy one. The line already
   names what broke; the colour is what makes you look at it. */
.status.bad {{ color: var(--orange); }}

/* ---- prose fallback: the Claude engine and every error page render here ---- */
.prose {{ background: var(--group); border-radius: 14px; padding: 16px; }}
.prose > :last-child, .prose .error > :last-child {{ margin-bottom: 0; }}
.prose h1 {{ margin: 0 0 10px; font-size: 22px; line-height: 28px; font-weight: 700; letter-spacing: -0.4px; }}
.prose h2 {{ display: block; margin: 22px 0 8px; }}
.prose > h2:first-child {{ margin-top: 0; }}
.prose h3, .prose h4, .prose h5, .prose h6 {{ margin: 18px 0 6px; font-size: 17px; line-height: 22px; font-weight: 600; letter-spacing: -0.4px; }}
.prose p, .prose li {{ font-size: 15px; line-height: 21px; letter-spacing: -0.24px; color: var(--label-2); }}
.prose p {{ margin: 0 0 10px; }}
.prose li {{ margin: 4px 0; }}
.prose ul, .prose ol {{ margin: 0 0 10px; padding-left: 22px; }}
.prose a {{ color: var(--tint); text-decoration: none; }}
.prose a:hover {{ text-decoration: underline; }}
.prose pre {{ background: var(--bg); border-radius: 10px; padding: 12px 14px; margin: 0 0 10px; overflow-x: auto; }}
.prose pre code {{ background: none; padding: 0; font-size: 13px; }}
.prose blockquote {{ margin: 0 0 10px; padding: 2px 0 2px 14px; border-left: 3px solid var(--tint); }}
.prose hr {{ border: 0; border-top: 0.5px solid var(--sep); margin: 16px 0; }}
.prose .table-wrap {{ overflow-x: auto; margin: 0 0 10px; }}
.prose table {{ border-collapse: collapse; width: 100%; font-size: 14px; }}
.prose th, .prose td {{ padding: 8px 10px; border-bottom: 0.5px solid var(--sep); }}
.prose th {{ color: var(--label-2); font-weight: 600; }}
.prose .error {{ background: var(--bg); border-radius: 10px; padding: 16px; margin: 0 0 10px; }}
.prose .error h3 {{ margin-top: 0; }}
/* The error well is already --bg; a --bg code block inside it would vanish. */
.prose .error pre {{ background: var(--group-2); }}
</style>
<div class="app">
  <div class="col">
    <header class="nav{sticky}">
      {nav}
      <h1>{heading}</h1>
      {subtitle}
    </header>
    <main class="stack">
{body}
    </main>
  </div>
</div>
<script>
// The protocol handler regenerates latest.html in place; this page reloads
// itself until the embedded generation stamp changes. State lives in
// sessionStorage because location.reload() destroys every timer, so a
// slow regeneration would otherwise strand the old page after one poll.
(function () {{
  var STAMP = (document.querySelector('meta[name=generated]') || {{}}).content || '';
  var btn = document.getElementById('refresh');
  var busy = function () {{
    if (!btn) return;
    btn.classList.add('busy');
    btn.textContent = 'Refreshing…';
  }};
  try {{
    var want = sessionStorage.getItem('db-refresh-from');
    var tries = parseInt(sessionStorage.getItem('db-refresh-tries') || '0', 10);
    if (want !== null) {{
      if (want !== STAMP || tries >= 15) {{
        sessionStorage.removeItem('db-refresh-from');   // new content arrived, or give up
        sessionStorage.removeItem('db-refresh-tries');
      }} else {{
        busy();
        sessionStorage.setItem('db-refresh-tries', String(tries + 1));
        setTimeout(function () {{ location.replace('latest.html'); }}, 4000);
      }}
    }}
  }} catch (e) {{ /* sessionStorage unavailable: refresh still works, one shot */ }}
  // replace('latest.html'), not reload(): a window showing an archived day's
  // file would reload a page Refresh never rewrites and appear to do nothing.
  // Dated briefs and latest.html are siblings, so the relative path holds.
  if (btn) btn.addEventListener('click', function () {{
    busy();
    try {{
      sessionStorage.setItem('db-refresh-from', STAMP);
      sessionStorage.setItem('db-refresh-tries', '0');
    }} catch (e) {{}}
    setTimeout(function () {{ location.replace('latest.html'); }}, 4000);
  }});
}})();
</script>
"""


def render_page(*, heading: str, lede: str, body_html: str, meta_bits: list[str], footer: str) -> str:
    """Prose shell: markdown-derived bodies (Claude engine, error pages,
    render-last) inside the same HIG chrome the structured brief uses."""
    subtitle = f"<p>{inline(lede)}</p>" if lede else ""
    meta = " · ".join(htmllib.escape(b) for b in [*meta_bits, footer] if b)
    status = f'<section><p class="status">{meta}</p></section>' if meta else ""
    return PAGE.format(
        nav=NAV_HTML,
        sticky=NAV_STICKY,
        title=htmllib.escape(f"Daily Brief - {heading}"),
        heading=htmllib.escape(heading),
        subtitle=subtitle,
        body=f'<section><div class="prose">{body_html}</div></section>{status}',
        generated=dt.datetime.now().isoformat(timespec="seconds"),
    )


def split_tldr(md: str) -> tuple[str, str]:
    """Peel the `TLDR:` contract line off the front, if the model honoured it."""
    lines = md.strip().split("\n")
    for idx, line in enumerate(lines[:4]):
        m = re.match(r"^\s*(?:\*\*)?TL;?DR:?(?:\*\*)?\s*(.+?)\s*(?:\*\*)?$", line, re.I)
        if m and m.group(1).strip():
            rest = "\n".join(lines[:idx] + lines[idx + 1 :]).strip()
            return m.group(1).strip(), rest
    # Fall back to the first real sentence so the toast still says something.
    for line in lines:
        s = line.strip()
        if s and not s.startswith("#") and not _HR.match(s):
            return re.sub(r"[*_`]", "", s)[:110], md.strip()
    return "Your brief is ready.", md.strip()


# ---------------------------------------------------------------- composition


DEFAULT_SECTION_TITLES = {
    "news": "Headlines",
    "tech": "Tech",
    "audio": "Audio & DSP",
    "sport": "Sport",
    "science": "Science",
    "climate": "Climate",
    "nature": "Nature",
    "film": "Film & series",
    "local": "Local",
}


def _md_link(text: str, url: str) -> str:
    """Markdown-safe link text: ] and ) in a headline would break the link."""
    safe = text.replace("[", "(").replace("]", ")")
    url = (url or "").replace("(", "%28").replace(")", "%29")
    return f"[{safe}]({url})" if url else safe


def compose_markdown(cfg: dict, today: dt.date, secs: dict, notices: list[str]) -> str:
    """Turn collected sections into the brief.

    Deliberately terse: one screen, headlines only, no feed descriptions, and a
    fixed section order so the eye learns where to look. Sections that failed
    say so out loud -- a missing section and a broken one must never look alike.
    """
    import sources as S

    out: list[str] = []
    head: list[str] = []

    # --- TLDR ---------------------------------------------------------------
    w = secs.get("weather")
    u = (w.data.get("units") if w and w.usable else None) or S.units_from(cfg.get("units"))
    TEMP, WIND, PRECIP = u["temperature_symbol"], u["wind_symbol"], u["precipitation_symbol"]

    bits = []
    if w and w.usable:
        d = w.data
        cond = d["condition"]
        degree = TEMP[:1]          # "°" from "°C", or "" if a symbol ever lacks it
        bits.append(f"{cond}, {S.fmt(d['high'], degree)}/{S.fmt(d['low'], TEMP)}")
        if d["precip_prob"] is not None and d["precip_prob"] >= 30:
            bits.append(f"rain {S.fmt(d['precip_prob'], '%')}")
    n_news = sum(
        len(s.data) for k, s in secs.items() if k.startswith("feed:") and s.usable
    )
    n_tech = len(secs["tech"].data[: int(cfg.get("tech_items", 2))]) if secs.get("tech") and secs["tech"].usable else 0
    if n_news or n_tech:
        bits.append(f"{n_news + n_tech} things to read")
    tldr = ", ".join(bits) if bits else "Data sources were unavailable this morning."
    out.append(f"TLDR: {tldr[:110]}")
    out.append("")

    for note in notices:
        head.append(f"> **{note}**")
    if head:
        out.extend(head + [""])

    # --- Today --------------------------------------------------------------
    out.append("## Today")
    if w is None:
        pass
    elif w.usable:
        d = w.data
        line = f"{d['condition']}, **{S.fmt(d['high'], TEMP)} / {S.fmt(d['low'], TEMP)}**"
        if d["precip_prob"] is not None:
            line += f", rain {S.fmt(d['precip_prob'], '%')}"
        if d["precip_mm"]:
            line += f" ({S.fmt(d['precip_mm'], PRECIP, 1)})"
        if d["wind_mph"] is not None:
            line += f", wind {S.fmt(d['wind_mph'], WIND)}"
        out.append(line)
        # The daily code is the day's worst condition, so it can say "Overcast"
        # on a morning that is currently clear. Show both or it reads wrong.
        now = []
        if d["now_temp"] is not None:
            now.append(f"Now **{S.fmt(d['now_temp'], TEMP)}**")
            if d["now_condition"] and d["now_condition"] != d["condition"]:
                now[-1] += f" ({d['now_condition']})"
        if d["sunrise"] and d["sunset"]:
            now.append(f"sun {d['sunrise']}–{d['sunset']}")
        if now:
            out.append(" · ".join(now) + ".")
    else:
        out.append(f"*Weather unavailable — {w.reason}*")

    bh = secs.get("bankholiday")
    if bh and bh.usable:
        d = bh.data
        when = _when_phrase(d["days"])
        out.append(f"**{d['title']}** bank holiday {when} ({d['date']:%a %d %b}).")
    elif bh and bh.status == S.FAILED:
        out.append(f"*Bank holidays unavailable — {bh.reason}*")
    out.append("")

    # --- Feed sections, in the order the feeds are configured ---------------
    titles = dict(DEFAULT_SECTION_TITLES, **(cfg.get("section_titles") or {}))
    for section in S.feed_sections(cfg):
        sec = secs.get(f"feed:{section}")
        if sec is None:
            continue
        out.append(f"## {titles.get(section, section.replace('-', ' ').title())}")
        if sec.usable:
            for it in sec.data:
                when = f" {it.when.astimezone():%H:%M}" if it.when else ""
                out.append(f"- **{it.source}**{when} — {_md_link(it.title, it.link)}")
            if sec.reason:
                out.append(f"- *partial: {sec.reason}*")
        else:
            out.append(f"*Unavailable — {sec.reason}*")
        out.append("")

    # --- Tech ---------------------------------------------------------------
    techs = secs.get("tech")
    if techs is not None:
        out.append("## Tech")
        if techs.usable:
            for it in techs.data[: int(cfg.get("tech_items", 2))]:
                out.append(f"- **{it.source}** — {_md_link(it.title, it.link)}")
        elif techs.status == S.EMPTY:
            out.append(f"*Nothing above the score threshold ({techs.reason}).*")
        else:
            out.append(f"*Tech unavailable — {techs.reason}*")
        out.append("")

    # --- On this day --------------------------------------------------------
    otd = secs.get("onthisday")
    if otd is not None and otd.usable:
        out.append("## On this day")
        out.append(f"**{otd.data['year']}** — {otd.data['text']}")
        out.append("")
    elif otd is not None and otd.status == S.FAILED:
        out.append("## On this day")
        out.append(f"*Unavailable — {otd.reason}*")
        out.append("")

    # --- Status footer ------------------------------------------------------
    # This single line is what turns every silent degradation into a visible
    # one: a source that quietly starts 403ing shows up here, not as a brief
    # that just gets shorter month by month.
    total = len(secs)
    ok = sum(1 for s in secs.values() if s.status in (S.OK, S.EMPTY))
    broken = [f"{k} ({s.reason[:40]})" for k, s in sorted(secs.items()) if s.status == S.FAILED]
    out.append("---")
    if broken:
        out.append(f"Sources {ok}/{total} — failed: " + ", ".join(broken))
    else:
        out.append(f"Sources {ok}/{total} OK")

    return "\n".join(out).strip()


def _location_fingerprint(loc: dict) -> str:
    """What the stored coordinates were derived from."""
    return "|".join(
        str(loc.get(k, "") or "").strip().lower() for k in ("postcode", "city", "country")
    )


def resolve_location(cfg: dict, *, save: bool = True) -> tuple[dict, str | None]:
    """Turn the location settings into coordinates, re-resolving when they change.

    This is what makes `location` a real setting rather than a display field: if
    you hand-edit `city` or `postcode` in config.json, the cached lat/lon no
    longer matches its fingerprint, so it is recomputed instead of silently
    giving you last month's city's weather.

    Precedence: explicit lat/lon > postcode > city.
    """
    import sources as S

    loc = dict(cfg.get("location") or {})
    want = _location_fingerprint(loc)
    has_coords = loc.get("latitude") is not None and loc.get("longitude") is not None

    # Coordinates typed in by hand, with nothing to derive them from: trust them.
    if has_coords and not (loc.get("postcode") or loc.get("city")):
        return loc, None
    # Cache still matches what it was derived from.
    if has_coords and loc.get("resolved_from") == want:
        # Older versions kept the UK holiday calendar for places abroad.
        if _abroad(loc.get("label", "")):
            cfg["bank_holiday_division"] = ""
        return loc, None

    if loc.get("postcode"):
        sec = S.postcode_lookup(loc["postcode"])
        source = f"postcode {loc['postcode']}"
    elif loc.get("city"):
        sec = S.geocode(loc["city"], loc.get("country", ""))
        source = f"city {loc['city']}"
    else:
        return loc, "no location set — run `dailybrief.py setup \"Your City\"`"

    if not sec.usable:
        if has_coords:
            # Keep working with the stale coordinates, but say so out loud.
            return loc, f"could not re-resolve {source} ({sec.reason}); using previous coordinates"
        return loc, f"could not resolve {source}: {sec.reason}"

    d = sec.data
    loc.update(
        latitude=d["latitude"], longitude=d["longitude"], label=d["label"], resolved_from=want
    )
    log(f"location re-resolved from {source} -> {d['label']} ({d['latitude']}, {d['longitude']})")

    cfg["bank_holiday_division"] = _uk_division(d)

    if save:
        cfg["location"] = loc
        try:
            _save_cfg(cfg)
        except OSError as exc:
            log(f"WARN: could not cache resolved location ({exc})")
    return loc, None


_UK_COUNTRIES = {"United Kingdom", "England", "Scotland", "Wales", "Northern Ireland"}


def _uk_division(place: dict) -> str:
    """The bank-holiday calendar for a geocoded place, or "" outside the UK.

    Scotland and Northern Ireland have genuinely different bank holidays. Names
    are matched whole: "New South Wales" is not Wales.
    """
    if (place.get("country_code") or "GB") != "GB":
        return ""
    parts = {p.strip() for p in str(place.get("label", "")).split(",")}
    parts.add(place.get("country", ""))
    if "Northern Ireland" in parts:
        return "northern-ireland"
    if "Scotland" in parts:
        return "scotland"
    if place.get("country_code") == "GB" or parts & _UK_COUNTRIES:
        return "england-and-wales"
    return ""


def _abroad(label: str) -> bool:
    """True for a resolved label ("City, Region, Country") that is not in the UK."""
    return bool(label) and label.split(",")[-1].strip() not in _UK_COUNTRIES


def _esc(s) -> str:
    return htmllib.escape(str(s or ""), quote=True)


# Wording shared by compose_markdown and compose_page. Both renderers said these
# two things in identical words already; keeping one copy means they cannot drift
# apart later. Only the wording is shared -- the footer stays per-renderer on
# purpose, because merging it would change one renderer's failure text.
def _when_phrase(days: int) -> str:
    return "today" if days == 0 else ("tomorrow" if days == 1 else f"in {days} days")


def _section(*parts: str, title: str = "", dot: str = "") -> str:
    """One inset-grouped section: an optional uppercase header with an accent
    dot, then any number of cards, lists and footnotes. Spacing between the
    parts is CSS's job, so a caller only has to say what goes in."""
    inner = "".join(p for p in parts if p)
    if not inner:
        return ""
    head = ""
    if title:
        bullet = f'<span class="dot dot-{dot}"></span>' if dot else ""
        head = f"<h2>{bullet}{_esc(title)}</h2>"
    return f"<section>{head}{inner}</section>"


def _note(html: str) -> str:
    """Grouped-list footer text: the explanatory line under a card."""
    return f'<p class="note">{html}</p>'


def _empty(text: str) -> str:
    """A section with nothing in it still gets its card, and says why."""
    return f'<div class="list"><div class="row empty">{_esc(text)}</div></div>'


def _unavail(reason: str) -> str:
    return _empty(f"Unavailable — {reason}")


def compose_page(cfg: dict, today: dt.date, secs: dict, notices: list[str],
                 stats: dict, tldr: str) -> str:
    """Render collected sections straight into the design's layout.

    Ported from Danny's "Daily Brief HIG" design file. Every element in that
    mock is generated from real data here, and every section keeps the
    ok/empty/failed distinction the mock had no reason to carry.
    """
    import netlib
    import sources as S

    B: list[str] = []

    if tldr:
        B.append(_section(f'<p class="lede">{_esc(tldr)}</p>'))
    for note in notices:
        B.append(_section(
            f'<div class="notice"><span class="dot"></span><span>{_esc(note)}</span></div>'
        ))

    # --- Weather -------------------------------------------------------------
    # The design's first card carries no header: it sits straight under the
    # large title, and the place line has moved up into that title's subtitle.
    bh = secs.get("bankholiday")
    bh_note = ""
    if bh is not None and bh.usable:
        d = bh.data
        bh_note = _note(f'<strong>{_esc(d["title"])}</strong> bank holiday '
                        f'{_esc(_when_phrase(d["days"]))} ({d["date"]:%a %d %b}).')

    w = secs.get("weather")
    if w is not None and w.usable:
        d = w.data
        u = d.get("units") or S.units_from(cfg.get("units"))
        unit_letter = u["temperature_symbol"].lstrip("°")
        now_n = S.fmt(d["now_temp"]) if d.get("now_temp") is not None else S.fmt(d["high"])
        cond = d.get("condition") or ""
        now_cond = d.get("now_condition") or ""
        # High/low and the "currently ..." detail share the right-hand block --
        # exactly where the design puts its two-line summary.
        right = [f'H:{S.fmt(d["high"], "°")} L:{S.fmt(d["low"], "°")}']
        if now_cond and now_cond != cond:
            right.append(f"Currently {now_cond.lower()}")
        stats_bits = [
            ("Rain", _esc(S.fmt(d["precip_prob"], "%"))),
            ("Wind", _esc(S.fmt(d["wind_mph"], u["wind_symbol"]))),
        ]
        # The mock shows sunset alone in its third cell; both times are real
        # data here and both fit the column, so neither is thrown away. Each
        # time is unbreakable and only the pair may wrap: on a 360px phone set
        # to a 12-hour clock the cell is narrower than "5:58am-8:54pm", and
        # `overflow-wrap: anywhere` would otherwise split it mid-time.
        if d.get("sunrise") and d.get("sunset"):
            stats_bits.append(("Sun", f'<span class="nb">{_esc(d["sunrise"])}</span>–'
                                      f'<wbr><span class="nb">{_esc(d["sunset"])}</span>'))
        cells = "".join(
            f'<div class="wx-stat"><span class="k">{_esc(k)}</span>'
            f'<span class="v">{v}</span></div>' for k, v in stats_bits
        )
        B.append(_section(
            '<div class="card wx"><div class="wx-top"><div>'
            + (f'<p class="wx-cond">{_esc(cond)}</p>' if cond else "")
            + f'<div class="wx-now"><span class="n">{_esc(now_n)}</span>'
              f'<span class="u">°{_esc(unit_letter)}</span></div></div>'
            + f'<p class="wx-hl">{"<br>".join(_esc(x) for x in right)}</p></div>'
            + f'<div class="wx-stats">{cells}</div></div>',
            bh_note,
        ))
    elif w is not None:
        B.append(_section(_unavail(w.reason), bh_note, title="Weather"))
    elif bh_note:
        B.append(_section(bh_note))

    # --- Feed sections (Headlines, Audio & DSP, ...) -------------------------
    titles = dict(DEFAULT_SECTION_TITLES, **(cfg.get("section_titles") or {}))
    for section in S.feed_sections(cfg):
        sec = secs.get(f"feed:{section}")
        if sec is None:
            continue
        title = titles.get(section, section.replace("-", " ").title())
        dot = SECTION_DOT.get(section, "tint")
        if sec.usable:
            rows = []
            for it in sec.data:
                when = f"{it.when.astimezone():%H:%M}" if it.when else ""
                meta = " · ".join(x for x in (it.source, when) if x)
                rows.append(
                    f'<a class="row story" href="{_esc(it.link)}" rel="noopener noreferrer">'
                    f'<span class="body"><span class="t">{_esc(it.title)}</span>'
                    + (f'<span class="m">{_esc(meta)}</span>' if meta else "")
                    + '</span><span class="chev">›</span></a>'
                )
            B.append(_section(f'<div class="list">{"".join(rows)}</div>',
                              _note(f"partial: {_esc(sec.reason)}") if sec.reason else "",
                              title=title, dot=dot))
        else:
            B.append(_section(_unavail(sec.reason), title=title, dot=dot))

    # --- Tech (HN) -----------------------------------------------------------
    techs = secs.get("tech")
    if techs is not None:
        # Literal, not titles.get("tech"): compose_markdown hardcodes `## Tech`,
        # so honouring a section_titles override here alone would make the two
        # renderers disagree. Change both or neither.
        dot = SECTION_DOT["tech"]
        if techs.usable:
            rows = []
            for it in techs.data[: int(cfg.get("tech_items", 2))]:
                points = it.source.replace("HN ", "").strip()
                host = netlib.urlsplit_host(it.link)
                meta = " · ".join(x for x in (host, f"{points} points" if points else "") if x)
                rows.append(
                    f'<a class="row story" href="{_esc(it.link)}" rel="noopener noreferrer">'
                    f'<span class="body"><span class="t">{_esc(it.title)}</span>'
                    + (f'<span class="m">{_esc(meta)}</span>' if meta else "")
                    + '</span><span class="chev">›</span></a>'
                )
            B.append(_section(f'<div class="list">{"".join(rows)}</div>', title="Tech", dot=dot))
        elif techs.status == S.EMPTY:
            B.append(_section(
                _empty(f"Nothing above the score threshold ({techs.reason})."),
                title="Tech", dot=dot))
        else:
            B.append(_section(_unavail(techs.reason), title="Tech", dot=dot))

    # --- Paper of the day ----------------------------------------------------
    pap = secs.get("paper")
    if pap is not None:
        if pap.usable:
            d = pap.data
            when = f"{d['published'].astimezone():%a %d %b}" if d.get("published") else ""
            authors = ", ".join(d["authors"][:3]) + (" et al." if len(d["authors"]) > 3 else "")
            # A cached paper is still worth reading, but it is not today's, and
            # the brief must never let those two look identical.
            stale = pap.detail.get("stale")
            kicker = (f'arXiv {d["id"]} · {d["category"]} · ~{d["read_minutes"]} min abstract'
                      + (f" · {stale}" if stale else ""))
            byline = _esc(authors) + (f" · submitted {_esc(when)}" if when else "")
            B.append(_section(
                f'<div class="card"><p class="kicker">{_esc(kicker)}</p>'
                f'<a class="card-title" href="{_esc(d["link"])}" '
                f'rel="noopener noreferrer">{_esc(d["title"])}</a>'
                f'<p class="card-body">Abstract — {_esc(d["abstract"])}</p>'
                f'<div class="actions"><a class="pill" href="{_esc(d["link"])}" '
                'rel="noopener noreferrer">Read</a>'
                f'<span class="byline">{byline}</span></div></div>',
                title="Paper of the day"))
        elif pap.status == S.EMPTY:
            B.append(_section(_empty(pap.reason), title="Paper of the day"))
        else:
            B.append(_section(_unavail(pap.reason), title="Paper of the day"))

    # --- News of the day -----------------------------------------------------
    feat = secs.get("featured")
    if feat is not None:
        if feat.usable:
            d = feat.data
            bits = [d["source"]]
            if d.get("when"):
                bits.append(f'{d["when"].astimezone():%a %d %b}')
            if d.get("read_minutes"):
                bits.append(f'~{d["read_minutes"]} min')
            B.append(_section(
                f'<div class="card"><p class="kicker">{_esc(" · ".join(bits))}</p>'
                f'<a class="card-title" href="{_esc(d["link"])}" '
                f'rel="noopener noreferrer">{_esc(d["title"])}</a>'
                + (f'<p class="card-body">{_esc(d["summary"])}</p>' if d.get("summary") else "")
                + "</div>",
                title="News of the day"))
        else:
            B.append(_section(_unavail(feat.reason), title="News of the day"))

    # --- On this day ----------------------------------------------------------
    otd = secs.get("onthisday")
    if otd is not None:
        if otd.usable:
            B.append(_section(
                f'<div class="otd"><p><span class="yr">{_esc(otd.data["year"])}</span> — '
                f'{_esc(otd.data["text"])}</p></div>',
                title="On this day"))
        else:
            B.append(_section(_unavail(otd.reason), title="On this day"))

    # --- Status footer --------------------------------------------------------
    total = len(secs)
    ok = sum(1 for s in secs.values() if s.status in (S.OK, S.EMPTY))
    took = (stats.get("duration_ms", 0) or 0) / 1000 or stats.get("elapsed_s", 0)
    bits = [f"{ok} of {total} sources OK"]
    broken = [f"{k.replace('feed:', '')} ({s.reason[:40]})"
              for k, s in sorted(secs.items()) if s.status == S.FAILED]
    if broken:
        bits[0] = f"{ok} of {total} sources OK — failed: " + ", ".join(broken)
    if took:
        bits.append(f"built in {took:.1f}s")
    if stats.get("engine", "local") == "local":
        bits.append("no credentials")
    B.append(_section(f'<p class="status{" bad" if broken else ""}">'
                      f'{_esc(" · ".join(bits))}</p>'))

    heading = today.strftime("%A %d %B")
    loc_label = ((cfg.get("location") or {}).get("label") or "").split(",")[0]
    subtitle = (f'<p>{_esc(loc_label or "Location not set")} · '
                f'{dt.datetime.now():%H:%M}</p>')
    return PAGE.format(
        nav=NAV_HTML,
        sticky=NAV_STICKY,
        title=_esc(f"Daily Brief - {heading}"),
        heading=_esc(heading),
        subtitle=subtitle,
        body="\n".join(B),
        generated=dt.datetime.now().isoformat(timespec="seconds"),
    )


def collect_sections(cfg: dict, today: dt.date) -> tuple[dict, list[str]]:
    """Fetch everything, plus any whole-run warnings worth a banner."""
    import netlib
    import sources as S

    notices: list[str] = []

    netlib.reset_clock_check()
    reachable, why = netlib.online()
    if not reachable:
        # A captive portal returns HTTP 200 with a login page for every request,
        # so without this check the brief looks merely quiet rather than broken.
        notices.append(f"OFFLINE — {why}. Nothing fetched today.")
        offline = {k: S.Section(k, S.FAILED, reason=why) for k in (cfg.get("sections") or [])}
        return offline, notices

    # Only after we know the network is usable: a hand-edited city or postcode
    # must take effect on the next run rather than silently keep serving the
    # previous coordinates' weather. No-ops when nothing changed.
    _loc, loc_problem = resolve_location(cfg)
    if loc_problem:
        notices.append(loc_problem)

    # base_dir explicitly: collect() otherwise resolves the paper
    # cache next to sources.py, which stops being the data directory the moment
    # the code and the user's files are not in the same place.
    secs = S.collect(cfg, today, int(cfg.get("deadline_seconds", 90)), base_dir=BASE)

    skew = netlib.clock_skew_minutes()
    if skew is not None and skew > 10:
        notices.append(
            f"System clock is {skew:.0f} min off server time — date-based sections may be wrong."
        )
    return secs, notices


# ---------------------------------------------------------------- claude


def sections_to_json(secs: dict) -> str:
    def enc(o):
        if isinstance(o, (dt.date, dt.datetime)):
            return o.isoformat()
        if hasattr(o, "__dict__"):
            return dict(o.__dict__)
        return str(o)

    payload = {
        k: {"status": s.status, "reason": s.reason, "data": s.data} for k, s in sorted(secs.items())
    }
    return json.dumps(payload, default=enc, ensure_ascii=False, indent=2)


def build_prompt(cfg: dict, secs: dict, notices: list[str], today: dt.date) -> str:
    """Claude is a *writer* here, not a researcher.

    All the data is already fetched deterministically, so Claude never web-searches.
    That makes the run fast, cheap, and impossible to hallucinate a headline into.
    """
    style = ""
    prompt_file = BASE / cfg.get("prompt_file", "prompt.md")
    if prompt_file.exists():
        # utf-8-sig, like read_json: prompt.md exists to be hand-edited, and
        # Notepad writes a BOM that plain "utf-8" decodes as a literal U+FEFF
        # glued to the user's first word (strip() does not remove it).
        style = prompt_file.read_text("utf-8-sig").strip()

    now = dt.datetime.now().astimezone()
    parts = [
        # The date comes from `today` -- the one clock read the whole run shares --
        # so a run that crosses midnight does not tell Claude a different date
        # than the one the data was collected for. The clock time is still "now".
        f"Today is {today.strftime('%A, %d %B %Y')}, local time {now.strftime('%H:%M')}.",
        "",
        "Below is TODAY'S DATA, already fetched from live sources. Write my daily brief",
        "using ONLY this data. Do not search, do not add facts, do not invent headlines.",
        "",
        "```json",
        sections_to_json(secs),
        "```",
        "",
        "Rules:",
        '- A section with status "failed" MUST be reported as unavailable, with its reason.',
        '  Never silently omit it -- a broken section and a quiet one must not look alike.',
        '- A section with status "empty" genuinely has nothing to report; say so in a few words.',
        "- Keep the whole brief to roughly one screen. Headlines only, no summaries of articles.",
        "- Keep every link as a markdown link to the exact url given.",
        "- End with a `---` rule and a one-line source count.",
    ]
    if notices:
        parts += ["", "Lead with these warnings, prominently:"] + [f"- {n}" for n in notices]
    if style:
        parts += ["", "Style preferences from the user:", "", style]
    return "\n".join(parts)


def run_claude(cfg: dict, secs: dict, notices: list[str], today: dt.date,
               claude: str | None = None, auth_checked: bool = False) -> tuple[str, dict]:
    # engine=auto has already run resolve_claude() and check_auth() to decide it
    # was going to come here at all; repeating them spawns a second
    # `claude auth status` child, each with its own 60s timeout, inside a run
    # that already has a deadline. Both are re-done when the caller passes
    # nothing, so the engine=claude path keeps its own checks -- and no result is
    # cached across calls, because on Android this interpreter outlives a sign-in.
    claude = claude or resolve_claude(cfg)
    if not claude:
        raise BriefError(
            "Could not find the `claude` executable. Set \"claude_path\" in config.json.",
            "The `claude` executable was not found on PATH.\n\n"
            "Set an explicit path in `config.json`:\n\n"
            "```\n\"claude_path\": \"C:\\\\Users\\\\Danny\\\\.local\\\\bin\\\\claude.exe\"\n```",
        )
    if not auth_checked and not os.environ.get("ANTHROPIC_API_KEY"):
        signed_in, _method = check_auth(claude)
        if not signed_in:
            raise auth_error()
    prompt = build_prompt(cfg, secs, notices, today)
    tools = [t for t in cfg.get("tools", []) if t]

    args = [claude, "-p", "--output-format", "json", "--no-session-persistence"]
    if cfg.get("model"):
        args += ["--model", str(cfg["model"])]
    if tools:
        args += ["--tools", ",".join(tools), "--allowedTools", ",".join(tools)]
    add_dirs = [d for d in cfg.get("add_dirs", []) if d]
    if add_dirs:
        args += ["--add-dir", *add_dirs]
    if cfg.get("max_budget_usd"):
        args += ["--max-budget-usd", str(cfg["max_budget_usd"])]
    args += ["--append-system-prompt", OUTPUT_CONTRACT]
    args += [str(a) for a in cfg.get("extra_args", [])]

    workspace = BASE / "workspace"
    workspace.mkdir(parents=True, exist_ok=True)

    log(f"Invoking: {claude} -p --model {cfg.get('model')} (tools: {','.join(tools) or 'default'})")
    started = dt.datetime.now()
    proc = subprocess.run(
        args,
        input=prompt,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        cwd=str(workspace),
        timeout=int(cfg.get("timeout_seconds", 900)),
        creationflags=CREATE_NO_WINDOW if os.name == "nt" else 0,
    )
    elapsed = (dt.datetime.now() - started).total_seconds()

    def looks_like_auth(text: str) -> bool:
        low = text.lower()
        return "authenticate" in low or "oauth" in low or "not logged in" in low

    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout or "").strip()[-1500:]
        if looks_like_auth(detail):
            raise auth_error()
        raise BriefError(f"claude exited {proc.returncode}.\n\n{detail}")

    raw = (proc.stdout or "").strip()
    stats: dict = {"elapsed_s": elapsed}
    text = raw
    try:
        payload = json.loads(raw)
        if isinstance(payload, dict):
            if payload.get("is_error"):
                detail = str(payload.get("result") or raw[:1500])
                if looks_like_auth(detail):
                    raise auth_error()
                raise BriefError(f"claude reported an error: {detail}")
            text = payload.get("result") or ""
            for key in ("total_cost_usd", "duration_ms", "num_turns", "session_id"):
                if key in payload:
                    stats[key] = payload[key]
    except json.JSONDecodeError:
        log("WARN: --output-format json did not return JSON; using raw stdout")

    text = (text or "").strip()
    if not text:
        raise BriefError("claude returned an empty brief.")
    return text, stats


def credential_available(cfg: dict) -> tuple[bool, str, str | None]:
    """(have a credential, how, the resolved claude path if one was resolved).

    The third element exists so engine=auto can hand what it already found to
    run_claude instead of making it spawn `claude auth status` a second time.
    None on the API-key path simply means resolve_claude was never called.
    """
    if os.environ.get("ANTHROPIC_API_KEY"):
        return True, "ANTHROPIC_API_KEY", None
    claude = resolve_claude(cfg)
    if claude:
        ok, method = check_auth(claude)
        if ok:
            return True, f"claude CLI ({method})", claude
    return False, "none", claude if claude else None


def generate(cfg: dict, today: dt.date) -> tuple[str, dict, dict]:
    """Collect the data, then render it with whichever engine is available.

    The data collection is identical either way, so a missing credential costs
    you the prose styling and nothing else -- never the brief itself.
    """
    t0 = time.monotonic()
    secs, notices = collect_sections(cfg, today)

    engine = str(cfg.get("engine", "local")).lower()
    claude_path: str | None = None
    auth_checked = False
    if engine == "auto":
        have, how, claude_path = credential_available(cfg)
        # auto has just proved the credential works; saying so lets run_claude
        # skip the identical check. engine=claude passes neither and still does
        # its own, so auth_error() and its fix-it markdown are unaffected.
        auth_checked = have
        engine = "claude" if have else "local"
        log(f"engine=auto resolved to {engine} (credential: {how})")

    if engine == "claude":
        try:
            markdown, stats = run_claude(cfg, secs, notices, today,
                                         claude=claude_path, auth_checked=auth_checked)
            stats["engine"] = "claude"
            return markdown, stats, secs, notices
        except Exception as exc:  # noqa: BLE001 - never let the AI layer break the brief
            log(f"WARN: Claude synthesis failed ({exc}); rendering locally instead")
            notices.append(f"Claude synthesis failed ({str(exc).splitlines()[0][:120]}) — rendered locally.")

    # elapsed_s is what the footer's "built in Xs" reads. Wall clock, not the sum
    # of Section.elapsed_ms: the collectors overlap, so summing them would
    # overstate the time the user actually waited.
    return (compose_markdown(cfg, today, secs, notices),
            {"engine": "local", "elapsed_s": round(time.monotonic() - t0, 1)},
            secs, notices)


# ---------------------------------------------------------------- toast / window


def send_toast(title: str, body: str, *, launch: str = LAUNCH_URI, attribution: str = "") -> bool:
    """Notify the user however this platform does it. False means they were not told."""
    return platform_shim.notify(
        title,
        body,
        launch=launch,
        attribution=attribution,
        icon=ICON_PATH,
        log=log,
    )


def find_browser(cfg: dict) -> str | None:
    configured = cfg.get("browser", "auto")
    if configured and configured not in ("auto", "default") and Path(configured).exists():
        return configured
    if configured == "default":
        return None
    pf, pf86, lad = (
        os.environ.get("ProgramFiles", r"C:\Program Files"),
        os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)"),
        os.environ.get("LOCALAPPDATA", ""),
    )
    for cand in (
        Path(pf86) / "Microsoft/Edge/Application/msedge.exe",
        Path(pf) / "Microsoft/Edge/Application/msedge.exe",
        Path(pf) / "Google/Chrome/Application/chrome.exe",
        Path(pf86) / "Google/Chrome/Application/chrome.exe",
        Path(lad) / "Google/Chrome/Application/chrome.exe" if lad else Path("/nonexistent"),
    ):
        if cand.exists():
            return str(cand)
    return None


def open_brief(cfg: dict | None = None, path: Path | None = None) -> None:
    cfg = cfg or load_config()
    target = path or LATEST_HTML
    if not target.exists():
        LATEST_HTML.parent.mkdir(parents=True, exist_ok=True)
        LATEST_HTML.write_text(
            render_page(
                heading="No brief yet",
                lede="Nothing has been generated on this machine so far.",
                body_html="<p>Run <code>python dailybrief.py run</code> to generate one now, "
                "or wait for the scheduled task to fire.</p>",
                meta_bits=[],
                footer="Daily Brief",
            ),
            "utf-8",
        )
        target = LATEST_HTML
    url = "file:///" + urllib.parse.quote(str(target.resolve()).replace("\\", "/"), safe="/:")
    browser = find_browser(cfg)
    if browser:
        try:
            subprocess.Popen(
                [browser, f"--app={url}", f"--window-size={cfg.get('window_size', '1040,1120')}"],
                creationflags=CREATE_NO_WINDOW if os.name == "nt" else 0,
            )
            return
        except OSError as exc:
            log(f"WARN: app-window launch failed ({exc}); falling back to default handler")
    platform_shim.open_path(target, log=log)


# ---------------------------------------------------------------- icon


def _render_icon(size: int) -> list[list[tuple[int, int, int, int]]]:
    """Rounded gradient tile with 'text line' bars, drawn proportionally.

    Geometry scales with the size rather than being hardcoded, because a 64px
    design shrunk to 16px turns to mush -- at small sizes the bars are dropped
    to two and thickened so they stay legible in the taskbar.
    """
    radius = max(2.0, size * 0.22)
    bar_h = max(1, round(size * 0.085))
    if size < 20:
        spec = ((0.34, 0.22, 0.78), (0.58, 0.22, 0.62))
    else:
        spec = ((0.35, 0.23, 0.77), (0.52, 0.23, 0.69), (0.69, 0.23, 0.58))
    bars = [(round(y * size), round(x0 * size), round(x1 * size)) for y, x0, x1 in spec]

    def coverage(x: int, y: int) -> float:
        dx = max(radius - x, x - (size - 1 - radius), 0.0)
        dy = max(radius - y, y - (size - 1 - radius), 0.0)
        return max(0.0, min(1.0, radius - (dx * dx + dy * dy) ** 0.5 + 0.5))

    rows = []
    for y in range(size):
        t = y / max(1, size - 1)
        base = (int(37 + (124 - 37) * t), int(99 + (58 - 99) * t), int(235 + (237 - 235) * t))
        row = []
        for x in range(size):
            r, g, b = base
            for by, bx0, bx1 in bars:
                if by <= y < by + bar_h and bx0 <= x < bx1:
                    r = g = b = 255
                    break
            row.append((r, g, b, int(coverage(x, y) * 255)))
        rows.append(row)
    return rows


def _png_chunk(tag: bytes, data: bytes) -> bytes:
    return (struct.pack(">I", len(data)) + tag + data
            + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF))


def _png_bytes(rows) -> bytes:
    size = len(rows)
    raw = b"".join(bytes([0]) + bytes(v for px in row for v in px) for row in rows)
    return (
        b"\x89PNG\r\n\x1a\n"
        + _png_chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0))
        + _png_chunk(b"IDAT", zlib.compress(raw, 9))
        + _png_chunk(b"IEND", b"")
    )


def _dib_bytes(rows) -> bytes:
    """A 32bpp BGRA DIB for an ICO entry.

    BMP rather than PNG for the small sizes: PNG-in-ICO is only guaranteed from
    256px, and the shell is the one place a half-supported format shows up as a
    black square rather than an error.
    """
    size = len(rows)
    # Height is doubled: the DIB carries an XOR image plus an AND mask.
    header = struct.pack("<IiiHHIIiiII", 40, size, size * 2, 1, 32, 0, size * size * 4, 0, 0, 0, 0)
    px = bytearray()
    for y in range(size - 1, -1, -1):          # DIBs are bottom-up
        for r, g, b, a in rows[y]:
            px += bytes((b, g, r, a))
    mask_stride = ((size + 31) // 32) * 4      # 1bpp, rows padded to 4 bytes
    return header + bytes(px) + bytes(mask_stride * size)


def write_icon(path: Path = ICON_PATH) -> Path:
    path.write_bytes(_png_bytes(_render_icon(64)))
    return path


def write_ico(path: Path = ICO_PATH, sizes=(16, 24, 32, 48, 64, 128, 256)) -> Path:
    """A multi-resolution .ico, which is what a Windows shortcut needs.

    128 is a BMP on purpose: the shell reads the 256 PNG entry happily, but
    GDI+ (System.Drawing.Icon) cannot, and would otherwise fall back to 64px
    and look soft on a high-DPI display.
    """
    blobs = []
    for size in sizes:
        rows = _render_icon(size)
        blobs.append(_png_bytes(rows) if size >= 256 else _dib_bytes(rows))
    out = struct.pack("<HHH", 0, 1, len(sizes))
    offset = 6 + 16 * len(sizes)
    for size, blob in zip(sizes, blobs):
        dim = 0 if size >= 256 else size       # 0 means 256 in an ICO directory
        out += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(blob), offset)
        offset += len(blob)
    path.write_bytes(out + b"".join(blobs))
    return path


# ---------------------------------------------------------------- commands


def publish_latest(src: Path) -> None:
    """Atomically replace latest.html.

    The Refresh flow has a browser reloading this exact file on a timer, so a
    plain copyfile can be read mid-write and render as a truncated page.
    os.replace is atomic on the same volume: readers see old or new, never half.

    The tmp name carries pid+thread id because on Android the Refresh button and
    BriefWorker can both be inside cmd_run in one interpreter; a shared tmp name
    makes two atomic writes into one spliced file.
    """
    tmp = LATEST_HTML.with_name(f"latest.html.{os.getpid()}.{threading.get_ident()}.tmp")
    try:
        shutil.copyfile(src, tmp)
        os.replace(tmp, LATEST_HTML)
    except BaseException:
        # Per-thread names never collide, so without this cleanup a failed
        # replace leaves them accumulating in briefs/ forever.
        try:
            tmp.unlink()
        except OSError:
            pass
        raise


def prune_old(keep_days: int, today: dt.date | None = None) -> None:
    if keep_days <= 0:
        return
    cutoff = (today or dt.date.today()) - dt.timedelta(days=keep_days)
    for f in BRIEFS_DIR.glob("????-??-??.*"):
        try:
            if dt.date.fromisoformat(f.stem) < cutoff:
                f.unlink()
        except (ValueError, OSError):
            continue


def _retry_marker(day: str) -> Path:
    """Present while the day's brief is a failure page or fetched nothing."""
    return BRIEFS_DIR / f"{day}.retry"


def cmd_run(args) -> int:
    cfg = load_config()
    BRIEFS_DIR.mkdir(parents=True, exist_ok=True)
    platform_shim.register_url_handler(log)
    # One clock read for the whole command. A claude run can span 15 minutes
    # (timeout_seconds), and a run that crosses midnight must not file the 15th's
    # data under the 14th's name, nor head it with the 14th's date.
    day = dt.date.today()
    today = day.isoformat()
    html_path = BRIEFS_DIR / f"{today}.html"

    if html_path.exists() and not args.force and not _retry_marker(today).exists():
        log(f"Brief for {today} already exists; skipping (use --force to regenerate)")
        if args.open:
            open_brief(cfg, html_path)
        return 0

    log(f"--- generating brief for {today} (engine={cfg.get('engine')}) ---")
    try:
        markdown, stats, secs, notices = generate(cfg, day)
        log(
            "sections: "
            + ", ".join(f"{k}={s.status}" for k, s in sorted(secs.items()))
        )
    except Exception as exc:  # noqa: BLE001 - surface every failure to the user
        log(f"ERROR: {exc}")
        explain = getattr(exc, "markdown", None)
        detail = markdown_to_html(explain) if explain else markdown_to_html(f"```\n{exc}\n```")
        html_path.write_text(
            render_page(
                heading=day.strftime("%A %d %B"),
                lede="The brief could not be generated.",
                body_html=f'<div class="error"><h3>What went wrong</h3>{detail}</div>'
                f"<p>Full log: <code>logs\\dailybrief.log</code></p>",
                meta_bits=["Failed", dt.datetime.now().strftime("%H:%M")],
                footer="Daily Brief - failed run",
            ),
            "utf-8",
        )
        _retry_marker(today).touch()
        publish_latest(html_path)
        save_state(last_run=dt.datetime.now().isoformat(timespec="seconds"), last_status="error",
                   last_error=str(exc)[:500])
        if cfg.get("toast", True):
            send_toast("Daily Brief failed", str(exc).split("\n")[0][:180],
                       attribution="Click to see details")
        return 1

    (BRIEFS_DIR / f"{today}.md").write_text(markdown, "utf-8")
    tldr, body_md = split_tldr(markdown)

    engine = stats.get("engine", "local")
    if engine == "local":
        # The structured renderer: the design's layout built from section data.
        page = compose_page(cfg, day, secs, notices, stats, tldr)
    else:
        # Claude wrote prose; keep it, in the same chrome.
        meta_bits = [dt.datetime.now().strftime("%H:%M"), f"{engine}/{cfg.get('model')}"]
        if stats.get("total_cost_usd") is not None:
            meta_bits.append(f"${float(stats['total_cost_usd']):.3f}")
        page = render_page(
            heading=day.strftime("%A %d %B"),
            lede=tldr,
            body_html=markdown_to_html(body_md),
            meta_bits=meta_bits,
            footer=str(today),
        )
    html_path.write_text(page, "utf-8")
    # Offline, or every source down: keep the page, but let the next unforced
    # run (the logon trigger, the timer) try again instead of skipping the day.
    if secs and all(s.status == "failed" for s in secs.values()):
        _retry_marker(today).touch()
    else:
        _retry_marker(today).unlink(missing_ok=True)
    publish_latest(html_path)
    from previews import reading_previews, notification_body
    from fileio import write_text_atomic
    previews = reading_previews(secs, today)
    previews["html_mtime_ns"] = (BRIEFS_DIR / "latest.html").stat().st_mtime_ns
    write_text_atomic(BRIEFS_DIR / "latest-preview.json", json.dumps(previews, ensure_ascii=False))
    prune_old(int(cfg.get("keep_days", 60)), day)
    save_state(last_run=dt.datetime.now().isoformat(timespec="seconds"), last_status="ok",
               last_brief=str(html_path), last_cost=stats.get("total_cost_usd"),
               last_engine=stats.get("engine", "local"),
               last_sections={k: s.status for k, s in sorted(secs.items())},
               last_error="")   # clear it, or a stale error outlives the failure
    log(f"Brief written to {html_path} ({len(markdown)} chars)")

    if cfg.get("toast", True):
        send_toast("Your daily brief is ready", notification_body(previews, tldr[:180]),
                   attribution="Paper + climate · Click to read")
    if args.open or cfg.get("auto_open", False):
        open_brief(cfg, html_path)
    return 0


def cmd_render_last(args) -> int:
    mds = sorted(BRIEFS_DIR.glob("????-??-??.md"))
    if not mds:
        print("No saved markdown to re-render.")
        return 1
    src = mds[-1]
    tldr, body_md = split_tldr(src.read_text("utf-8"))
    out = src.with_suffix(".html")
    out.write_text(
        render_page(
            heading=dt.date.fromisoformat(src.stem).strftime("%A %d %B"),
            lede=tldr,
            body_html=markdown_to_html(body_md),
            meta_bits=["Re-rendered", dt.datetime.now().strftime("%H:%M")],
            footer=src.stem,
        ),
        "utf-8",
    )
    publish_latest(out)
    print(f"Re-rendered {src.name} -> {out}")
    if args.open:
        open_brief(load_config(), out)
    return 0


def has_coords_stale(loc: dict) -> bool:
    """True when the settings have been edited since the coordinates were cached."""
    if loc.get("latitude") is None:
        return False
    if not (loc.get("city") or loc.get("postcode")):
        return False
    return loc.get("resolved_from") != _location_fingerprint(loc)


def _S_units(cfg: dict) -> dict:
    import sources as S

    return S.units_from(cfg.get("units"))


def cmd_setup(args) -> int:
    """Resolve a place to coordinates and store the location settings."""
    import sources as S

    _require_readable_config()
    cfg = load_config()
    loc = dict(cfg.get("location") or {})

    if args.postcode:
        sec = S.postcode_lookup(args.postcode)
        if not sec.usable:
            print(f"Could not resolve postcode {args.postcode!r}: {sec.reason}")
            return 1
        chosen = sec.data
        loc.update(postcode=chosen["postcode"], city="", country="GB")
    else:
        if not args.city:
            print("Give a city, or --postcode for a UK postcode.")
            return 1
        sec = S.geocode(args.city, args.country or "")
        if not sec.usable:
            print(f"Could not resolve {args.city!r}: {sec.reason}")
            print("Try a fuller name (e.g. 'Newcastle upon Tyne') or add --country GB.")
            return 1

        candidates = sec.detail["candidates"]
        if args.pick is not None:
            if not 0 <= args.pick < len(candidates):
                print(f"--pick must be 0..{len(candidates) - 1}")
                return 1
            chosen = candidates[args.pick]
        else:
            chosen = candidates[0]

        if len(candidates) > 1:
            print(f"{len(candidates)} places matched {args.city!r}:")
            for n, c in enumerate(candidates):
                mark = "->" if c is chosen else "  "
                pop = f"{c['population']:,}" if c["population"] else "unknown"
                print(f" {mark} [{n}] {c['label']}  (pop {pop})")
            print("\nRe-run with --pick N to choose a different one, or --country GB to filter.\n")
        loc.update(city=args.city, postcode="", country=args.country or "")

    was_abroad = _abroad(loc.get("label", ""))
    loc.update(
        latitude=chosen["latitude"], longitude=chosen["longitude"], label=chosen["label"]
    )
    loc["resolved_from"] = _location_fingerprint(loc)
    cfg["location"] = loc

    # Scotland and Northern Ireland genuinely differ; a hardcoded division would
    # be wrong every year with no error at all.
    division = _uk_division(chosen)
    cfg["bank_holiday_division"] = division
    sections = list(cfg.get("sections") or [])
    if not division:
        print("Non-UK location: UK bank holidays will not be shown.")
    elif was_abroad and "bankholiday" not in sections:
        # Older versions removed the section when you set a place abroad.
        cfg["sections"] = sections + ["bankholiday"]

    for key, value in (("temperature", args.temperature), ("wind", args.wind), ("clock", args.clock)):
        if value:
            cfg.setdefault("units", dict(DEFAULT_CONFIG["units"]))[key] = value

    _save_cfg(cfg)
    units = cfg.get("units") or DEFAULT_CONFIG["units"]
    print(f"Location  : {chosen['label']} ({chosen['latitude']}, {chosen['longitude']})")
    print(f"Holidays  : {cfg.get('bank_holiday_division') or 'off'}")
    print(f"Units     : {units['temperature']}, {units['wind']}, {units['clock']}")
    print(f"\nSaved to {CONFIG_PATH}. Generate a brief now:\n  python dailybrief.py run --force --open")
    return 0


class ConfigError(OSError):
    """config.json exists but cannot be read, so it must not be replaced."""


def _require_readable_config() -> None:
    """load_config() falls back to defaults; saving those would erase the file."""
    if CONFIG_PATH.exists():
        try:
            read_json(CONFIG_PATH)
        except (OSError, ValueError) as exc:
            raise ConfigError(f"config.json could not be read ({exc}). Nothing was changed: "
                              "fix it, or move it aside, then try again.") from exc


def _save_cfg(cfg: dict) -> None:
    from fileio import write_text_atomic

    _require_readable_config()
    write_text_atomic(CONFIG_PATH, json.dumps(cfg, indent=2, ensure_ascii=False))


def _find_feed(feeds: list[dict], name: str) -> int:
    for i, f in enumerate(feeds):
        if f["name"].lower() == name.lower():
            return i
    return -1


def cmd_sources(args) -> int:
    """List, add, edit, enable/disable, remove and test the brief's feeds."""
    import sources as S

    cfg = load_config()
    feeds = S.configured_feeds(cfg)
    action = args.action

    # `sources test https://...` and `sources add "Name" https://...` both read
    # naturally; accept a bare URL in the name slot rather than demanding a
    # placeholder argument to hold its place.
    if args.name.startswith(("http://", "https://")) and not args.url:
        args.url, args.name = args.name, ""

    if action == "list":
        if not feeds:
            print("No feeds configured.")
            return 0
        width = max(len(f["name"]) for f in feeds)
        print(f"{'':2} {'NAME'.ljust(width)}  {'SECTION':<10} {'MAX':>3} {'MAXAGE':>7}  URL")
        for f in feeds:
            mark = "  " if f["enabled"] else "off"
            print(f"{mark:2} {f['name'].ljust(width)}  {f['section']:<10} "
                  f"{f['max_items']:>3} {str(f['max_age_hours']) + 'h':>7}  {f['url']}")
        builtins = [s for s in ("weather", "tech", "onthisday", "bankholiday")
                    if s in (cfg.get("sections") or [])]
        print(f"\nBuilt-in sections on: {', '.join(builtins) or 'none'}")
        print(f"Enabled feed sections: {', '.join(S.feed_sections(cfg)) or 'none'}")
        return 0

    if action == "test":
        targets = [f for f in feeds if not args.name or f["name"].lower() == args.name.lower()]
        if args.url:
            targets = [dict(S.FEED_DEFAULTS, name="(url)", url=args.url)]
        if not targets:
            print(f"No feed named {args.name!r}. Try `sources list`.")
            return 1
        bad = 0
        for f in targets:
            sec = S.probe_feed(f["url"], f["name"])
            if sec.usable:
                d = sec.detail
                age = d["newest_age_hours"]
                agetxt = "unknown age" if age is None else f"newest {age:.1f}h old"
                warn = "  <-- STALE" if age is not None and age > f.get("max_age_hours", 24) else ""
                print(f"  OK   {f['name']}: {d['count']} items, {agetxt}, {sec.elapsed_ms}ms{warn}")
                if d["redirected"]:
                    print(f"       redirected to {d['final_url']}")
                for it in sec.data[:3]:
                    print(f"         - {it.title[:88]}")
            else:
                bad += 1
                print(f"  FAIL {f['name']}: {sec.reason}")
        return 1 if bad else 0

    # --- mutating actions ---------------------------------------------------
    _require_readable_config()
    if action == "add":
        if _find_feed(feeds, args.name) >= 0 and not args.force:
            print(f"A feed named {args.name!r} already exists. Use `sources edit`, or --force.")
            return 1
        entry = S.normalise_feed({
            "name": args.name, "url": args.url, "section": args.section,
            "max_items": args.max_items, "max_age_hours": args.max_age, "enabled": True,
        })
        if entry is None:
            print("Need both a name and a url.")
            return 1

        # Validate before saving. Reuters and AP still resolve -- they just do
        # not serve feeds any more -- so "it returned 200" proves nothing.
        print(f"Checking {entry['url']} ...")
        probe = S.probe_feed(entry["url"], entry["name"])
        if not probe.usable:
            print(f"  FAIL {probe.reason}")
            if not args.force:
                print("\nNot saved. Re-run with --force to add it anyway.")
                return 1
            print("  --force given: adding despite the failure.")
        else:
            age = probe.detail["newest_age_hours"]
            age_txt = f", newest {age:.1f}h old" if age is not None else ""
            print(f"  OK   {probe.detail['count']} items{age_txt}")
            for it in probe.data[:3]:
                print(f"         - {it.title[:88]}")
            if probe.detail["redirected"]:
                print(f"  NOTE redirected to {probe.detail['final_url']} — saving the original")

        idx = _find_feed(feeds, args.name)
        if idx >= 0:
            feeds[idx] = entry
        else:
            feeds.append(entry)

    elif action == "edit":
        idx = _find_feed(feeds, args.name)
        if idx < 0:
            print(f"No feed named {args.name!r}. Try `sources list`.")
            return 1
        f = dict(feeds[idx])
        for key, value in (("url", args.url), ("section", args.section),
                           ("max_items", args.max_items), ("max_age_hours", args.max_age)):
            if value is not None:
                f[key] = value
        feeds[idx] = S.normalise_feed(f)
        print(f"Updated {args.name}.")

    elif action in ("enable", "disable"):
        idx = _find_feed(feeds, args.name)
        if idx < 0:
            print(f"No feed named {args.name!r}. Try `sources list`.")
            return 1
        feeds[idx]["enabled"] = action == "enable"
        print(f"{args.name} {action}d.")

    elif action == "remove":
        idx = _find_feed(feeds, args.name)
        if idx < 0:
            print(f"No feed named {args.name!r}. Try `sources list`.")
            return 1
        removed = feeds.pop(idx)
        print(f"Removed {removed['name']} ({removed['url']}).")

    else:
        print(f"Unknown action {action!r}.")
        return 1

    cfg["feeds"] = feeds
    cfg.pop("news_feeds", None)          # migrated into `feeds`
    cfg.pop("news_per_source", None)     # superseded by per-feed max_items

    # A section only renders when it is listed in `sections`, so keep that in
    # step automatically rather than making it a second thing to remember.
    sections = list(cfg.get("sections") or [])
    live = set(S.feed_sections(cfg))
    for s in live:
        if s not in sections:
            sections.append(s)
            print(f"Enabled the '{s}' section.")
    known_feed_sections = {f["section"] for f in feeds}
    for s in list(sections):
        if s in known_feed_sections and s not in live:
            sections.remove(s)
            print(f"Disabled the '{s}' section (no enabled feeds left in it).")
    cfg["sections"] = sections

    _save_cfg(cfg)
    print(f"\nSaved. {len(feeds)} feed(s) configured. Preview with:\n"
          f"  python dailybrief.py run --force --open")
    return 0


def cmd_protocol(args) -> int:
    """Entry point for dailybrief:<verb> URLs (toast clicks, the Refresh button).

    refresh regenerates latest.html IN PLACE and opens no window: the page that
    fired it reloads itself to pick up the new content.
    """
    verb = (args.url or "").split(":", 1)[-1].strip().lower().rstrip("/")
    if verb in ("", "open"):
        open_brief(load_config())
        return 0
    if verb == "refresh":
        ns = argparse.Namespace(force=True, open=False)
        return cmd_run(ns)
    log(f"WARN: unknown protocol verb {verb!r}; opening instead")
    open_brief(load_config())
    return 0


def cmd_check(_args) -> int:
    """Hit every configured source and report what worked."""
    import sources as S

    cfg = load_config()
    print("Checking connectivity and every configured source...\n")
    secs, notices = collect_sections(cfg, dt.date.today())
    for note in notices:
        print(f"  !! {note}")
    width = max((len(k) for k in secs), default=10)
    for k, s in sorted(secs.items()):
        flag = {"ok": "OK   ", "empty": "EMPTY", "failed": "FAIL "}.get(s.status, s.status)
        n = len(s.data) if isinstance(s.data, list) else ""
        print(f"  {flag} {k:<{width}}  {s.elapsed_ms:>5}ms  {str(n):>3}  {s.reason[:60]}")
    bad = [k for k, s in secs.items() if s.status == S.FAILED]
    print(f"\n{len(secs) - len(bad)}/{len(secs)} sources usable.")
    return 1 if bad else 0


def cmd_status(_args) -> int:
    cfg = load_config()
    state = {}
    if STATE_PATH.exists():
        try:
            state = read_json(STATE_PATH)
        except (OSError, ValueError):
            pass
    engine = str(cfg.get("engine", "local")).lower()
    have, how, _claude = (credential_available(cfg) if engine != "local"
                          else (False, "not needed", None))
    effective = engine if engine != "auto" else ("claude" if have else "local")
    loc = cfg.get("location") or {}

    print(f"Program dir : {BASE}")
    print(f"engine      : {engine}" + (f" -> {effective}" if engine == "auto" else ""))
    print(f"credential  : {how}" + ("" if engine != "local" else " (local engine needs none)"))
    src = loc.get("postcode") or loc.get("city") or "fixed coordinates"
    coords = (
        f"{loc['latitude']}, {loc['longitude']}"
        if loc.get("latitude") is not None else "unresolved"
    )
    stale = has_coords_stale(loc)
    print(f"location    : {loc.get('label') or 'NOT SET -- run `dailybrief.py setup <city>`'}")
    print(f"  from      : {src} -> {coords}" + ("   (CHANGED — re-resolves next run)" if stale else ""))
    u = _S_units(cfg)
    print(f"units       : {u['temperature']}, {u['wind']}, {u['precipitation']}, {u['clock']}")
    print(f"holidays    : {cfg.get('bank_holiday_division') or 'off'}")
    print(f"sections    : {', '.join(cfg.get('sections') or [])}")
    if effective == "claude":
        print(f"model       : {cfg.get('model')}")
        print(f"prompt      : {BASE / cfg.get('prompt_file', 'prompt.md')}")
    print(f"browser     : {find_browser(cfg) or 'system default'}")
    print(f"last run    : {state.get('last_run', 'never')} ({state.get('last_status', '-')})")
    if state.get("last_error"):
        print(f"last error  : {state['last_error']}")
    briefs = sorted(BRIEFS_DIR.glob("????-??-??.html"))
    print(f"briefs kept : {len(briefs)}" + (f" (newest {briefs[-1].stem})" if briefs else ""))
    return 0


def main() -> int:
    # A brief contains °C, en-dashes and non-Latin names. The console here is
    # cp1252, which raises UnicodeEncodeError on those. Under pythonw stdout is
    # None entirely, so every print() would throw AttributeError.
    for stream in (sys.stdout, sys.stderr):
        if stream is not None and hasattr(stream, "reconfigure"):
            try:
                stream.reconfigure(encoding="utf-8", errors="replace")
            except (OSError, ValueError):
                pass
    if sys.stdout is None:
        sys.stdout = open(os.devnull, "w", encoding="utf-8")
    if sys.stderr is None:
        sys.stderr = open(os.devnull, "w", encoding="utf-8")

    ap = argparse.ArgumentParser(prog="dailybrief", description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd")

    p_run = sub.add_parser("run", help="generate today's brief")
    p_run.add_argument("--force", action="store_true", help="regenerate even if today's brief exists")
    p_run.add_argument("--open", action="store_true", help="open the window when done")
    p_run.set_defaults(func=cmd_run)

    p_open = sub.add_parser("open", help="open the most recent brief")
    p_open.set_defaults(func=lambda a: (open_brief(), 0)[1])

    p_toast = sub.add_parser("toast-test", help="fire a sample toast")
    p_toast.set_defaults(
        func=lambda a: 0 if send_toast("Daily Brief", "Toast plumbing works. Click to open the viewer.",
                                       attribution="Test notification") else 1
    )

    p_rl = sub.add_parser("render-last", help="re-render the last markdown without calling Claude")
    p_rl.add_argument("--open", action="store_true")
    p_rl.set_defaults(func=cmd_render_last)

    p_setup = sub.add_parser("setup", help="set location and unit settings")
    p_setup.add_argument("city", nargs="?", default="", help="e.g. \"Newcastle upon Tyne\"")
    p_setup.add_argument("--postcode", default="", help="UK postcode instead of a city, e.g. \"EH1 1YZ\"")
    p_setup.add_argument("--country", default="", help="ISO code to disambiguate a city, e.g. GB")
    p_setup.add_argument("--pick", type=int, default=None, help="choose the Nth candidate")
    p_setup.add_argument("--temperature", choices=["celsius", "fahrenheit"], help="temperature unit")
    p_setup.add_argument("--wind", choices=["mph", "kmh", "ms", "kn"], help="wind speed unit")
    p_setup.add_argument("--clock", choices=["24h", "12h"], help="sunrise/sunset clock format")
    p_setup.set_defaults(func=cmd_setup)

    p_src = sub.add_parser("sources", help="list, add, edit, enable/disable, remove or test feeds")
    p_src.add_argument("action",
                       choices=["list", "add", "edit", "remove", "enable", "disable", "test"])
    p_src.add_argument("name", nargs="?", default="", help="feed name, e.g. \"Ars Technica\"")
    p_src.add_argument("url", nargs="?", default=None, help="feed URL (for add/edit/test)")
    p_src.add_argument("--section", default=None,
                       help="which heading it appears under, e.g. news, tech, audio")
    p_src.add_argument("--max-items", type=int, default=None, dest="max_items",
                       help="how many items to take from this feed (default 2)")
    p_src.add_argument("--max-age", type=int, default=None, dest="max_age",
                       help="ignore items older than N hours (default 24)")
    p_src.add_argument("--force", action="store_true",
                       help="save even if the feed fails validation")
    p_src.set_defaults(func=cmd_sources)

    p_proto = sub.add_parser("protocol", help="handle a dailybrief: URL (used by toasts and the Refresh button)")
    p_proto.add_argument("url", nargs="?", default="dailybrief:open")
    p_proto.set_defaults(func=cmd_protocol)

    sub.add_parser("check", help="hit every source and report what worked").set_defaults(func=cmd_check)

    sub.add_parser("icon", help="regenerate icon.png and icon.ico").set_defaults(
        func=lambda a: (write_icon(), write_ico(),
                        print(f"Wrote {ICON_PATH}\nWrote {ICO_PATH}"), 0)[3]
    )
    sub.add_parser("status", help="show configuration and last run").set_defaults(func=cmd_status)

    args = ap.parse_args()
    if not getattr(args, "func", None):
        ap.print_help()
        return 0
    try:
        return args.func(args) or 0
    except ConfigError as exc:
        print(exc)
        return 1


if __name__ == "__main__":
    sys.exit(main())

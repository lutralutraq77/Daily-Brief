# Daily Brief

Builds a daily briefing from keyless public APIs, renders it as a standalone
HTML page, and announces it with a Windows toast. Click the toast, the brief
opens in a chromeless window.

**No credentials. No API keys. No sign-in. No cost.** Python 3.13 standard
library only — the HTTP layer, the feed parsers, the markdown renderer, the PNG
icon writer and the toast bridge are all stdlib + PowerShell.

Claude is optional. If a credential happens to exist, it can write the prose
instead; if it does not, you get the same data rendered locally.

---

## Setup

```bash
python dailybrief.py setup "Your City" --country GB
```

That is the only setup step. It resolves the city once, stores the coordinates,
and picks the right bank-holiday calendar (Scotland's genuinely differs from
England & Wales). Ambiguous names print a numbered pick-list — plain "Newcastle"
resolves to New South Wales, Australia on population alone, so `--country GB`
and `--pick N` are there for that.

Then:

```bash
python dailybrief.py run --force --open
```

To have it run every morning by itself:

```bash
powershell -ExecutionPolicy Bypass -File install.ps1 -Time 08:00
```

**What that installer touches**, so it holds no surprises: it registers a
per-user scheduled task called *Daily Brief*, two `HKCU` keys (a toast app
identity and a `dailybrief:` URL handler), and Start Menu / Desktop shortcuts.
All of it is user-scope — no administrator rights, nothing written outside your
own profile — and `uninstall.ps1` removes every piece of it. You do not need the
installer to use the program; the commands above work on their own.

---

## Location and unit settings

Everything lives in `config.json`. **Edit it and save — changes take effect on
the next run.** There is no need to re-run `setup`: if you change `city` or
`postcode`, the stored coordinates no longer match a fingerprint of what they
were derived from, so they are re-resolved automatically. An unchanged config
makes no lookup at all.

```jsonc
"location": {
  "city": "Edinburgh",     // a city name...
  "postcode": "",          // ...or a UK postcode. Postcode wins if both are set.
  "country": "GB",         // ISO code, disambiguates a city name
  "latitude": 55.9521,     // written for you; or set these yourself and clear
  "longitude": -3.1965,    //   city + postcode to pin exact coordinates
  "label": "Edinburgh, Scotland, United Kingdom",   // written for you
  "resolved_from": "|edinburgh|gb"                  // written for you, do not edit
},
"units": {
  "temperature": "celsius",   // celsius | fahrenheit
  "wind": "mph",              // mph | kmh | ms | kn
  "precipitation": "mm",      // mm | inch
  "clock": "24h"              // 24h | 12h  (sunrise/sunset)
}
```

Precedence is **latitude/longitude > postcode > city**. A postcode is more
precise than a city name and also determines the correct bank-holiday calendar
from the actual country rather than guessing. UK bank holidays are not shown for
a location outside the UK, and come back when you move back.

Or do it from the command line:

```bash
python dailybrief.py setup --postcode "EH1 1YZ" --temperature fahrenheit --clock 12h
```

`dailybrief.py status` shows the current settings and flags `(CHANGED — re-resolves
next run)` when you have edited them.

Two safeguards worth knowing:

- If a place stops resolving (typo, or the geocoder is down) but coordinates were
  cached, the brief still runs on the old coordinates **and says so at the top**
  rather than silently reporting the wrong city's weather.
- `config.json` is read as `utf-8-sig`, because Notepad and PowerShell's
  `Set-Content -Encoding UTF8` both write a UTF-8 BOM. Plain UTF-8 decoding
  fails on that, which would throw away your whole config silently.
  Units are requested from the API in the units you asked for rather than
  converted afterwards, so there is no rounding drift.

---

## Adding and editing sources

```bash
python dailybrief.py sources list
python dailybrief.py sources test https://cdm.link/feed/
python dailybrief.py sources add "CDM" https://cdm.link/feed/ --section audio --max-age 168
python dailybrief.py sources edit "BBC" --max-items 3
python dailybrief.py sources disable "Guardian"
python dailybrief.py sources remove "CDM"
```

`add` **fetches and parses the feed before saving it.** A source that no longer
serves a feed is refused rather than silently added and then silently empty —
which is exactly how Reuters, AP and KVR fail today. Use `--force` to override.

`--section` is just a heading name. Give it one that does not exist yet and a new
section appears in the brief, positioned in feed order and titled from
`section_titles` (with sensible defaults for `news`, `tech`, `audio`, `sport`,
`science`, `climate`, `film`, `local`). Enabling and disabling keeps `sections` in step for you.
Removing every feed leaves none; set `"feeds"` to `null` to get the built-in ones back.

`--max-age` matters more than it looks. The default 24h is right for a news wire
but wrong for a low-cadence blog: at 24h a weekly blog looks permanently broken.
CDM is set to 168h (a week) for that reason, and so is Carbon Brief — it is an
analysis desk, and the widest gap between posts measured on its feed was 146h.

Feeds are also plain entries in `config.json` if you would rather edit them
directly — RSS 2.0, Atom and RSS 1.0/RDF all parse.

---

## What's in it

| Section | Source | Cost |
|---|---|---|
| Weather | Open-Meteo forecast (`timezone=auto`) | keyless |
| Science | Phys.org + Guardian Science RSS, 3 items | keyless |
| Climate | Carbon Brief RSS, 2 items on a week's window — it publishes every few days, not daily | keyless |
| Film & series | Variety + Hollywood Reporter RSS, 1 each | keyless |
| Audio & DSP | any feeds you add via `sources add` | keyless |
| Tech | Hacker News via Algolia, 1 request | keyless |
| Paper of the day | newest arXiv submission in `paper_categories` (default `eess.AS`, `cs.SD`) | keyless |
| News of the day | one story + standfirst from `featured_feed` (default Guardian Long Read) | keyless |
| On this day | Wikimedia on-this-day feed | keyless |
| Bank holiday | GOV.UK, **only** if one is within 10 days | keyless |

All requests run in parallel, typically about a second end to end.

## The look

The page is Danny's **"Daily Brief HIG"** design file: an Apple Human Interface
Guidelines dark layout. Black-ish `#1c1c1e` ground with `#2c2c2e` grouped
content, hairline `#48484a` separators, a `#7d7aff` periwinkle tint, the system
UI font, and a 430px centred column. The structure is iOS's: a large-title nav
bar, then inset grouped cards and lists under small uppercase headers, each with
an accent dot from the design's five-colour set. The token block sits at the top
of `PAGE` in `dailybrief.py`; the layout is generated per-section by
`compose_page`, so every element in the mock is real data here, and failed
sections say so instead of disappearing.

Two controls in the mock are deliberately **not** ported, because nothing sits
behind either: the nav bar's "Edit" button (there is no editing surface) and the
paper card's "Save" pill (nothing saves). The row chevron is kept only on rows
that really are links.

The **Refresh** button works from the static page: it fires `dailybrief:refresh`
(the same protocol the toast uses), which regenerates `latest.html` in place;
the page polls its own generation stamp and reloads when it changes. The first
click, Edge asks "Open pythonw?" — tick *always allow* and it never asks again.

The Claude engine (`"engine": "claude"`) still renders its prose in the same
chrome, via the `.prose` styles.

---

## How it runs

A per-user Scheduled Task named **Daily Brief** runs `pythonw.exe dailybrief.py run`
daily at 08:00. `pythonw` means no console window flashes.

It has a trigger daily at 08:00, one at logon (3 minutes in), and two retries at
09:00 and 12:00 (one and four hours after whatever time you pick).
`-StartWhenAvailable` alone is supposed to catch up a missed run, but on
2026-08-14 an unexpected shutdown left the PC off at 08:00 and no catch-up
fired — hence the logon trigger, which is the real safety net. It costs nothing
on a normal day: `run` skips when today's brief already exists, and only
`--force` regenerates. A run that failed, or that fetched nothing because the
machine was offline, does not count: the next unforced run tries again.

Change the time by re-running the installer — it is idempotent:

```bash
powershell -ExecutionPolicy Bypass -File install.ps1 -Time 07:15
```

---

## Commands

| Command | What it does |
|---|---|
| `dailybrief.py setup "City" --country GB` | Resolve and store your location |
| `dailybrief.py run --force --open` | Generate now and open the window |
| `dailybrief.py check` | Hit every source, report what worked and how fast |
| `dailybrief.py status` | Engine, location, sections, last run |
| `dailybrief.py open` | Reopen the most recent brief |
| `dailybrief.py toast-test` | Fire a sample toast |
| `dailybrief.py render-last` | Re-render the last markdown, no network |
| `Start-ScheduledTask -TaskName 'Daily Brief'` | Test the scheduled path as Windows runs it |

---

## Optional: let Claude write it

Set `"engine": "claude"` (or `"auto"`) in `config.json`. The data is still
fetched the same way — Claude receives it as JSON and only writes the prose, so
it cannot invent a headline or a temperature, and it never web-searches.

It needs one of:

- `claude setup-token` in a terminal (long-lived token, survives unattended runs), or
- an `ANTHROPIC_API_KEY` environment variable.

`"auto"` uses Claude if a credential exists and falls back to local silently.
If Claude fails mid-run for any reason, the brief renders locally rather than
failing — you never lose the brief to the optional layer.

Edit `prompt.md` for style. It is ignored entirely by the local engine.

---

## Design notes

Every source here was verified with live requests, and the failure modes below
are ones that actually happened during that testing. They are worth knowing
before changing anything.

**Dead sources — do not re-add.** Reuters RSS is gone. AP serves 2 MB of HTML
where a feed used to be. CNN returns HTTP 200 with content frozen since 2023 —
the worst kind of failure, because it looks fine. Sound on Sound is 410 and KVR
returns its HTML homepage with a 200.

**A failed section never looks like a quiet one.** Every collector returns
`ok` / `empty` / `failed`, and `failed` is printed with its reason. Without this
the brief silently shrinks over months and reads like slow news.

**The footer is load-bearing.** `Sources 5/5 OK` is what makes a source that
quietly starts 403ing visible on the morning it happens.

**Things that bite on this specific machine:**

- Windows ships no IANA tz database, so `zoneinfo.ZoneInfo('Europe/London')`
  raises. Nothing here imports `zoneinfo`; Open-Meteo returns pre-localised
  naive timestamps instead.
- The console is cp1252. Writing `°C` or a Cyrillic name to it raises
  `UnicodeEncodeError`, and under `pythonw` `sys.stdout` is `None` so `print()`
  raises `AttributeError`. `main()` handles both.
- `parsedate_to_datetime` returns *naive* datetimes for the `-0000` form and
  *raises* on garbage, so mixing feeds crashes a merged sort. Everything goes
  through `netlib.parse_when`.
- One undefined entity (`&nbsp;`) makes ElementTree throw and takes the whole
  feed with it. `netlib.xml_safe` resolves them first.
- Open-Meteo geocoding returns HTTP 200 with **no `results` key at all** for a
  no-match, and its results are not ordered by importance.
- `daily[0]` is not necessarily today — it is the *location's* day, not the
  machine's. The weather collector indexes by date and never by `[0]`.
- `value or 0` treats a genuine 0 °C or 0% rain as missing. Only `is None` is
  correct; `sources.fmt()` enforces it.
- Captive portals return HTTP 200 with a login page for every request. There is
  a connectivity pre-flight, and bodies are sniffed before parsing.

## Tests

```bash
python tests\run_all.py
```

Five suites: the markdown renderer, the failure-mode hardening (feed parsing,
encodings, tri-state sections), location/units settings, notification previews,
and regressions (retries, config safety, network errors, the run deadline). The
location suite needs the network. Run them after changing anything in
`netlib.py`, `sources.py` or the renderer.

## Packaged builds

The collectors are standard-library Python that emits HTML, so the same code
runs on all three platforms. Only three things differ per platform — where
files live, how a notification is shown, and how a file is opened — and
`platform_shim.py` is the only place that knows the difference.

**Requires Python 3.12 or newer.** The code uses PEP 701 f-strings (multi-line
expressions and backslash escapes inside the braces), which are a `SyntaxError`
on 3.11 and earlier.

### Windows (.exe)

```bash
powershell -ExecutionPolicy Bypass -File packaging\windows\build.ps1
```

Produces `dist\windows\DailyBrief\` with `DailyBrief.exe` (console, for the CLI)
and `DailyBriefw.exe` (windowless, for the scheduled run — a console app on a
daily timer flashes a black window in your face). Config, `briefs\` and `logs\`
live beside the exes, so the folder is the whole install; set `DAILYBRIEF_HOME`
to put them elsewhere.

Both exes share one `_internal\` payload rather than embedding a copy each,
which is most of the download. **The folder travels as a unit** — copying
`DailyBrief.exe` out on its own gives a broken install. Rebuilding keeps the
files the app wrote there. The first run registers the `dailybrief:` link for
your user, so the notification and the Refresh button work.

### Arch Linux

```bash
cd packaging/arch && makepkg -si
```

Installs the modules to `/usr/lib/dailybrief`, a launcher to `/usr/bin`, and a
systemd **user** timer. `/usr` is read-only at runtime, so user data goes to
`~/.local/share/dailybrief` and the launcher seeds a config on first run.

```bash
systemctl --user enable --now dailybrief.timer
```

It runs at 08:00, and again at 09:00, 10:00, 12:00 and 16:00 in case the earlier
run failed or had no network. Those do nothing once the day's brief exists.

`libnotify` gives you desktop notifications and `xdg-utils` opens the brief;
without them the app says so and carries on.

### Android (.apk)

```bash
powershell -ExecutionPolicy Bypass -File packaging\android\build.ps1 assembleRelease
```

The APK embeds CPython via [Chaquopy](https://chaquo.com/chaquopy/) and runs the
same collectors byte for byte — the Kotlin shell only owns the UI, the daily
`WorkManager` job and the notification. The build copies every top-level `*.py`
from the repo root at build time, so the app cannot drift from the desktop
builds.

**One APK per ABI.** Chaquopy ships a whole CPython runtime per architecture, so
a combined APK was 45 MB of which a third could never run on the device it was
installed on. Install `app-arm64-release.apk` on a phone; `app-x86_64-release.apk`
is for the emulator.

This is done with product flavours, not the usual `splits { abi { … } }`, because
the two options are mutually exclusive here: AGP rejects `ndk.abiFilters`
alongside `splits.abi`, and Chaquopy requires `ndk.abiFilters`. A flavour has its
own `abiFilters`, which satisfies both.

The app is one screen: the generated page, with buttons to change the city and
to generate a fresh brief. The daily run is about 08:00, and is retried a few
times if nothing could be fetched.

There is no offline story and no push: it fetches when it runs, exactly like the
desktop builds.

To sign it, create `packaging/android/keystore.properties`:

```properties
storeFile=dailybrief-release.jks
storePassword=...
keyAlias=dailybrief
keyPassword=...
```

## Uninstall

```bash
powershell -ExecutionPolicy Bypass -File uninstall.ps1
```

Removes the scheduled task and both `HKCU` registry keys. `-Purge` also deletes
generated briefs and logs. Everything is user-scope; nothing needed admin.

# Daily Brief

A daily briefing built from keyless public APIs: weather, headlines, a paper of
the day and a few extras, on one page. It runs on Windows, Linux and Android,
and tells you with a notification when the page is ready. The page and the phone
app are always dark.

**No credentials. No API keys. No sign-in. No cost.** It is one small Rust
program with nothing to install beside it.

Claude is optional. If you have a credential for it, it can write the prose; if
not, you get the same data laid out by the program itself.

---

## Download

Everything is on the [latest release](https://github.com/lutralutraq77/Daily-Brief/releases/latest).

| For | File |
|---|---|
| Windows | `DailyBrief-3.0.1-windows.zip` |
| Android phones, 7.0 or newer | `DailyBrief-3.0.1-arm64-v8a.apk` |
| Android emulators | `DailyBrief-3.0.1-x86_64.apk` |
| Linux, x86_64 | `dailybrief-3.0.1-linux-x86_64.tar.gz` |
| Arch Linux | Build it from this repository, as below |

---

## Setup

```bash
dailybrief setup "Your City" --country GB
```

That is the only setup step. It resolves the city once, stores the coordinates,
and picks the right bank-holiday calendar (Scotland's differs from England and
Wales). Ambiguous names print a numbered list. Plain "Newcastle" resolves to New
South Wales on population alone, so `--country GB` and `--pick N` are there for
that.

Then:

```bash
dailybrief run --force --open
```

On Windows the program is `DailyBrief.exe`. The commands are the same.

### Windows

Unzip the release anywhere and open a terminal in the folder. To have the brief
made every morning:

```bash
.\DailyBrief.exe install --time 08:00
```

**What that touches**, so it holds no surprises: a scheduled task called *Daily
Brief*, a Start Menu shortcut (and one on the desktop with `--desktop`), and two
`HKCU` keys, one for the name on notifications and one for `dailybrief:` links.
All of it is for your user only, with no administrator rights, and
`DailyBrief.exe uninstall` removes every piece. You do not need it to use the
program.

`DailyBriefw.exe` is the same program without a console window, so the daily run
does not flash a black box. Everything the program writes lives beside the exes,
or in `DAILYBRIEF_HOME` if you set it.

### Arch Linux

```bash
cd packaging/arch && makepkg -si
```

```bash
systemctl --user enable --now dailybrief.timer
```

It runs at 08:00, and again at 09:00, 10:00, 12:00 and 16:00 in case the earlier
run failed or had no network. Those do nothing once the day's brief exists. Your
files live in `~/.local/share/dailybrief`.

`libnotify` gives you notifications and `xdg-utils` opens the brief; without them
the program says so and carries on. On other distributions, the release has a
tarball with the program and the same systemd units. Unpacked in a folder of your
own, it keeps its files in that folder.

### Android

Install the `arm64-v8a` APK from the release. The `x86_64` one is for emulators.
It updates 3.0.0 in place. Anything older has a different signing key, so uninstall
that first, which erases its past briefs and your city.

The app is one screen: the page, with buttons to change the city and to make a
fresh brief. The daily run is at about 08:00, and is retried a few times if
nothing could be fetched. There is no push: it fetches when it runs, like the
desktop versions.

---

## Settings

Everything lives in `config.json`. **Edit it and save; changes take effect on the
next run.** If you change `city` or `postcode`, the coordinates are resolved again
by themselves. An unchanged config makes no lookup at all.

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
  "clock": "24h"              // 24h | 12h  (sunrise and sunset)
}
```

Or from the command line:

```bash
dailybrief setup --postcode "EH1 1YZ" --temperature fahrenheit --clock 12h
```

`dailybrief status` shows the current settings, and says so when you have edited
the location since the last run.

- UK bank holidays are not shown for a location outside the UK, and come back when
  you move back.
- If a place stops resolving but coordinates were stored, the brief uses the old
  ones **and says so at the top**.
- A `config.json` that cannot be read is never overwritten. The brief runs on the
  defaults and says that it did.

---

## Sources

| Section | Source |
|---|---|
| Weather | Open-Meteo forecast |
| Science | Phys.org and Guardian Science, 3 items |
| Climate | Carbon Brief, 2 items from the last three weeks, as it closes over Christmas |
| Nature | Nature, 1 item from the last week, corrections left out |
| Film & series | Variety and Hollywood Reporter, 1 each |
| Tech | Hacker News, 2 stories over 100 points |
| Paper of the day | newest arXiv submission in `paper_categories` (`eess.AS`, `cs.SD`) |
| News of the day | one story from `featured_feed` (Guardian Long Read) |
| On this day | Wikimedia |
| Bank holiday | GOV.UK, **only** if one is within 10 days |

Everything is fetched at the same time, usually in a second or two.

Add your own feeds. RSS 2.0, Atom and RSS 1.0 all work:

```bash
dailybrief sources list
dailybrief sources test https://cdm.link/feed/
dailybrief sources add "CDM" https://cdm.link/feed/ --section audio --max-age 168
dailybrief sources edit "CDM" --max-items 3
dailybrief sources disable "Variety"
dailybrief sources remove "CDM"
```

`add` **fetches and reads the feed before saving it**, so a dead source is refused
rather than added and then silently empty. Use `--force` to override.

`--section` is a heading name. A new one makes a new section, placed in feed order
and titled from `section_titles`. `--max-age` is in hours. The default of 24 is
right for a news wire, but makes a weekly blog look permanently broken.

Removing every feed leaves none. Set `"feeds"` to `null` to get the built-in ones
back. Do not bother with Reuters or AP (their feeds are gone) or CNN (its feed
answers, but has not changed since 2023).

---

## Commands

| Command | What it does |
|---|---|
| `setup "City" --country GB` | Resolve and store your location |
| `run` | Make today's brief, unless it exists. `--force` makes it again, `--open` opens it |
| `open` | Open the most recent brief |
| `check` | Try every source, and report what worked and how fast |
| `status` | Settings and the last run |
| `sources` | List, test, add, edit, remove, enable or disable feeds |
| `render-last` | Rebuild the page from the last brief, without the network |
| `toast-test` | Show a sample notification |
| `icon` | Write the icon files |
| `install`, `uninstall` | Windows only: the daily task, shortcut and links |

The page's **Refresh** button opens a `dailybrief:refresh` link, which makes a new
brief in place; the page reloads when it is ready. The first time, the browser
asks whether to open Daily Brief. Tick *always allow*.

A run that failed, or fetched nothing because the machine was offline, does not
count as the day's brief: the next run tries again.

---

## Optional: let Claude write it

Set `"engine": "claude"` (or `"auto"`) in `config.json`. The data is fetched the
same way. Claude receives it as JSON and only writes the prose, so it cannot
invent a headline or a temperature, and it never searches the web.

It needs the `claude` command line tool, and one of:

- `claude setup-token` in a terminal (a long-lived token, for unattended runs), or
- an `ANTHROPIC_API_KEY` environment variable.

`"auto"` uses Claude if a credential exists, and otherwise does without. If Claude
fails for any reason, the program lays the brief out itself. Edit `prompt.md` for
style.

---

## Building

You need a current stable Rust.

```bash
cargo build --release
```

```bash
cargo test
```

The tests need no network. `tests/golden` holds what version 2.0.0, which was
written in Python, answered for about 1,000 awkward inputs and for one whole brief.
The Rust must give the same answers, except that Carbon Brief may now be three weeks
quiet instead of one.

| Where | What |
|---|---|
| `src/sources.rs` | What is collected, and how each reply is read |
| `src/net.rs`, `proxy.rs`, `feed.rs`, `text.rs`, `dates.rs`, `url.rs` | Requests, and reading what the web sends |
| `src/compose.rs`, `page.rs`, `page.html`, `markdown.rs` | The brief and its page |
| `src/commands.rs`, `cli.rs`, `config.rs`, `location.rs` | The commands and the settings |
| `src/platform.rs`, `windows.rs`, `android.rs` | What differs between systems |
| `packaging/` | The Windows folder, the Arch package and the Android app |

**Windows and Linux downloads**, from Linux: `packaging/release.sh`. On Windows:

```bash
powershell -ExecutionPolicy Bypass -File packaging\windows\build.ps1
```

**Android** needs JDK 17 or newer, the Android SDK, NDK 28.2.13676358 and the Rust
targets `aarch64-linux-android` and `x86_64-linux-android`. Then, in
`packaging/android`:

```bash
gradle assembleRelease
```

The app is a thin Kotlin shell: the screen, the daily job and the notification.
The brief itself comes from the same Rust, through `packaging/android/jni`.

To sign it, create `packaging/android/keystore.properties`. Android only updates
an installed app with an APK signed by the same key.

```properties
storeFile=dailybrief-release-3.jks
storePassword=...
keyAlias=dailybrief
keyPassword=...
```

---

## Worth knowing before changing anything

- **A failed section never looks like a quiet one.** Every source ends as `ok`,
  `empty` or `failed`, and a failure is printed with its reason. Without this the
  brief shrinks over months and reads like slow news.
- **The footer matters.** `Sources 10/10 OK` is what shows a source that started
  refusing requests, on the morning it happens.
- Open-Meteo's first day is the *location's* day, not the machine's, so the
  weather is looked up by date.
- Open-Meteo's place search answers 200 with no `results` key when nothing
  matches, and its results are not in order of importance.
- A real 0 °C or 0% rain is a value, not a missing one.
- Captive portals answer 200 with a login page for every request. There is a
  connectivity check first, and replies are inspected before they are read.
- Notepad saves UTF-8 with a byte order mark. `config.json` is read with or
  without one.
- Feeds contain undefined entities, wrong encodings and markup that is not
  markup, such as `Vec<T>` in a headline. One bad item must not lose the feed.

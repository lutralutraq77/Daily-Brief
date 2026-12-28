//! The command line.

use std::env;

use crate::commands::{self, FeedArgs, Outcome, Setup};
use crate::config::ConfigError;
use crate::platform::{self, App};
use crate::say;

const ABOUT: &str = "\
Daily Brief: weather, headlines and papers from keyless public APIs, on one page.";

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Flag,
    Text,
    Int,
    OneOf(&'static [&'static str]),
}

/// An option (`--name`) or a positional argument (`name`).
struct Arg {
    name: &'static str,
    kind: Kind,
    help: &'static str,
}

const fn arg(name: &'static str, kind: Kind, help: &'static str) -> Arg {
    Arg { name, kind, help }
}

impl Arg {
    fn is_option(&self) -> bool {
        self.name.starts_with("--")
    }

    fn usage(&self) -> String {
        let value = match self.kind {
            Kind::Flag => String::new(),
            Kind::OneOf(choices) => format!("{{{}}}", choices.join(",")),
            Kind::Int => "N".into(),
            Kind::Text => self.name.trim_start_matches('-').to_uppercase(),
        };
        match (self.is_option(), self.kind) {
            (true, Kind::Flag) => self.name.into(),
            (true, _) => format!("{} {value}", self.name),
            (false, Kind::OneOf(_)) => value,
            (false, _) => self.name.into(),
        }
    }
}

struct Cmd {
    name: &'static str,
    help: &'static str,
    args: &'static [Arg],
    run: fn(&App, &Parsed) -> Outcome,
}

use Kind::{Flag, Int, OneOf, Text};

const COMMANDS: &[Cmd] = &[
    Cmd {
        name: "run",
        help: "generate today's brief",
        args: &[
            arg("--force", Flag, "regenerate even if today's brief exists"),
            arg("--open", Flag, "open the window when done"),
        ],
        run: |app, a| Ok(commands::run(app, a.flag("--force"), a.flag("--open"))?.code),
    },
    Cmd {
        name: "open",
        help: "open the most recent brief",
        args: &[],
        run: |app, _| commands::open(app),
    },
    Cmd {
        name: "status",
        help: "show configuration and last run",
        args: &[],
        run: |app, _| commands::status(app),
    },
    Cmd {
        name: "check",
        help: "hit every source and report what worked",
        args: &[],
        run: |app, _| commands::check(app),
    },
    Cmd {
        name: "setup",
        help: "set location and unit settings",
        args: &[
            arg("city", Text, "e.g. \"Newcastle upon Tyne\""),
            arg("--postcode", Text, "UK postcode instead of a city, e.g. \"EH1 1YZ\""),
            arg("--country", Text, "ISO code to disambiguate a city, e.g. GB"),
            arg("--pick", Int, "choose the Nth candidate"),
            arg("--temperature", OneOf(&["celsius", "fahrenheit"]), "temperature unit"),
            arg("--wind", OneOf(&["mph", "kmh", "ms", "kn"]), "wind speed unit"),
            arg("--clock", OneOf(&["24h", "12h"]), "sunrise and sunset clock format"),
        ],
        run: |app, a| {
            commands::setup(
                app,
                &Setup {
                    city: a.get("city").unwrap_or(""),
                    postcode: a.get("--postcode").unwrap_or(""),
                    country: a.get("--country").unwrap_or(""),
                    pick: a.int("--pick"),
                    units: [
                        ("temperature", a.get("--temperature")),
                        ("wind", a.get("--wind")),
                        ("clock", a.get("--clock")),
                    ],
                },
            )
        },
    },
    Cmd {
        name: "sources",
        help: "list, add, edit, enable, disable, remove or test feeds",
        args: &[
            arg(
                "action",
                OneOf(&["list", "add", "edit", "remove", "enable", "disable", "test"]),
                "what to do",
            ),
            arg("name", Text, "feed name, e.g. \"Ars Technica\""),
            arg("url", Text, "feed URL (for add, edit and test)"),
            arg("--section", Text, "the heading it appears under, e.g. news, tech, audio"),
            arg("--max-items", Int, "how many items to take from this feed (default 2)"),
            arg("--max-age", Int, "ignore items older than N hours (default 24)"),
            arg("--force", Flag, "save even if the feed fails validation"),
        ],
        run: |app, a| {
            let feed = FeedArgs {
                name: a.get("name").unwrap_or(""),
                url: a.get("url"),
                section: a.get("--section"),
                max_items: a.int("--max-items"),
                max_age: a.int("--max-age"),
                force: a.flag("--force"),
            };
            commands::sources(app, a.get("action").unwrap_or("list"), feed)
        },
    },
    Cmd {
        name: "render-last",
        help: "re-render the last saved brief without fetching anything",
        args: &[arg("--open", Flag, "open the window when done")],
        run: |app, a| commands::render_last(app, a.flag("--open")),
    },
    Cmd {
        name: "toast-test",
        help: "show a sample notification",
        args: &[],
        run: |app, _| commands::toast_test(app),
    },
    Cmd {
        name: "protocol",
        help: "handle a dailybrief: link (used by notifications and the Refresh button)",
        args: &[arg("url", Text, "dailybrief:open or dailybrief:refresh")],
        run: |app, a| commands::protocol(app, a.get("url").unwrap_or("dailybrief:open")),
    },
    Cmd {
        name: "icon",
        help: "write icon.png and icon.ico",
        args: &[],
        run: |app, _| commands::write_icons(app),
    },
    #[cfg(windows)]
    Cmd {
        name: "install",
        help: "schedule the daily run and add the shortcut, link handler and toast identity",
        args: &[
            arg("--time", Text, "when to run each day, as 24-hour HH:MM (default 08:00)"),
            arg("--task-name", Text, "name of the scheduled task (default \"Daily Brief\")"),
            arg("--skip-task", Flag, "do not schedule anything"),
            arg("--desktop", Flag, "also put a shortcut on the desktop"),
        ],
        run: |app, a| {
            let time = a.get("--time").unwrap_or("08:00");
            let task = a.get("--task-name").unwrap_or(crate::windows::TASK_NAME);
            let task = (!a.flag("--skip-task")).then_some(task);
            crate::windows::install(app, time, task, a.flag("--desktop"))
        },
    },
    #[cfg(windows)]
    Cmd {
        name: "uninstall",
        help: "remove everything that install created",
        args: &[
            arg("--task-name", Text, "name of the scheduled task (default \"Daily Brief\")"),
            arg("--purge", Flag, "also delete the briefs, logs and saved state"),
        ],
        run: |app, a| {
            let task = a.get("--task-name").unwrap_or(crate::windows::TASK_NAME);
            crate::windows::uninstall(app, task, a.flag("--purge"))
        },
    },
];

/// The values given, by argument name. A flag has an empty value.
#[derive(Debug, Default, PartialEq)]
struct Parsed(Vec<(&'static str, String)>);

impl Parsed {
    fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().rev().find(|(n, _)| *n == name).map(|(_, v)| v.as_str())
    }
    fn flag(&self, name: &str) -> bool {
        self.get(name).is_some()
    }
    fn int(&self, name: &str) -> Option<i64> {
        self.get(name)?.trim().parse().ok()
    }
}

/// Why parsing stopped.
#[derive(Debug, PartialEq)]
enum Stop {
    Help,
    Error(String),
}

fn parse(cmd: &Cmd, given: &[String]) -> Result<Parsed, Stop> {
    let fail = |msg: String| Err(Stop::Error(msg));
    let mut out = Parsed::default();
    let mut places = cmd.args.iter().filter(|a| !a.is_option());
    let mut given = given.iter();
    let mut only_places = false;
    while let Some(word) = given.next() {
        if only_places || !is_option(word) {
            let Some(place) = places.next() else {
                return fail(format!("unrecognized arguments: {word}"));
            };
            out.0.push((place.name, valid(place, word)?));
            continue;
        }
        match word.as_str() {
            "--" => only_places = true,
            "-h" | "--help" => return Err(Stop::Help),
            _ => {
                let (name, mut value) = match word.split_once('=') {
                    Some((name, value)) => (name, Some(value.to_owned())),
                    None => (word.as_str(), None),
                };
                let option = find_option(cmd, name)?;
                if option.kind == Flag {
                    if value.is_some() {
                        return fail(format!("argument {}: takes no value", option.name));
                    }
                    out.0.push((option.name, String::new()));
                    continue;
                }
                value = value.or_else(|| given.next().filter(|w| !is_option(w)).cloned());
                let Some(value) = value else {
                    return fail(format!("argument {}: expected one argument", option.name));
                };
                out.0.push((option.name, valid(option, &value)?));
            }
        }
    }
    // Only a place with fixed choices must be filled; the rest have defaults.
    match places.next() {
        Some(Arg { name, kind: OneOf(_), .. }) => {
            fail(format!("the following arguments are required: {name}"))
        }
        _ => Ok(out),
    }
}

/// Whether a word is written like an option. A lone dash, a negative number and a
/// phrase with a space in it are not.
fn is_option(word: &str) -> bool {
    let Some(rest) = word.strip_prefix('-').filter(|r| !r.is_empty()) else { return false };
    let number =
        rest.bytes().all(|b| b.is_ascii_digit() || b == b'.') && rest.parse::<f64>().is_ok();
    !number && (word.contains('=') || !word.contains(' '))
}

/// An option by its name, or by the start of it when that fits only one.
fn find_option<'a>(cmd: &'a Cmd, name: &str) -> Result<&'a Arg, Stop> {
    let options = || cmd.args.iter().filter(|a| a.is_option());
    if let Some(exact) = options().find(|a| a.name == name) {
        return Ok(exact);
    }
    let close: Vec<&Arg> =
        options().filter(|a| name.len() > 2 && a.name.starts_with(name)).collect();
    match close[..] {
        [one] => Ok(one),
        [] => Err(Stop::Error(format!("unrecognized arguments: {name}"))),
        _ => {
            let names: Vec<_> = close.iter().map(|a| a.name).collect();
            let names = names.join(", ");
            Err(Stop::Error(format!("ambiguous option: {name} could match {names}")))
        }
    }
}

fn valid(arg: &Arg, value: &str) -> Result<String, Stop> {
    let ok = match arg.kind {
        Int => value.trim().parse::<i64>().is_ok(),
        OneOf(choices) => choices.contains(&value),
        Flag | Text => true,
    };
    if ok {
        return Ok(value.to_owned());
    }
    let expected = match arg.kind {
        OneOf(choices) => format!("choose from {}", choices.join(", ")),
        _ => "expected a whole number".into(),
    };
    Err(Stop::Error(format!("argument {}: invalid value '{value}' ({expected})", arg.name)))
}

fn usage(cmd: &Cmd) -> String {
    let mut out = format!("usage: dailybrief {} [-h]", cmd.name);
    for a in cmd.args {
        let required = !a.is_option() && matches!(a.kind, OneOf(_));
        out += &if required { format!(" {}", a.usage()) } else { format!(" [{}]", a.usage()) };
    }
    out
}

fn help(cmd: &Cmd) -> String {
    let mut out = format!("{}\n\n{}\n", usage(cmd), cmd.help);
    for a in cmd.args {
        out += &format!("\n  {}\n      {}", a.usage(), a.help);
    }
    out
}

fn overview() -> String {
    let mut out =
        format!("usage: dailybrief [-h] [--version] <command> ...\n\n{ABOUT}\n\ncommands:");
    for c in COMMANDS {
        out += &format!("\n  {:<13}{}", c.name, c.help);
    }
    out + "\n\nRun `dailybrief <command> -h` for a command's options."
}

fn usage_error(usage: &str, msg: &str) -> i32 {
    eprintln!("{usage}\ndailybrief: error: {msg}");
    2
}

/// Run the program and return its exit code.
pub fn main() -> i32 {
    let given: Vec<String> =
        env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let name = match given.first().map(String::as_str) {
        None | Some("-h" | "--help") => {
            say!("{}", overview());
            return 0;
        }
        Some("--version") => {
            say!("dailybrief {}", env!("CARGO_PKG_VERSION"));
            return 0;
        }
        Some(name) => name,
    };
    let Some(cmd) = COMMANDS.iter().find(|c| c.name == name) else {
        let names: Vec<_> = COMMANDS.iter().map(|c| c.name).collect();
        let msg = format!("invalid command '{name}' (choose from {})", names.join(", "));
        return usage_error("usage: dailybrief [-h] [--version] <command> ...", &msg);
    };
    let args = match parse(cmd, &given[1..]) {
        Ok(args) => args,
        Err(Stop::Help) => {
            say!("{}", help(cmd));
            return 0;
        }
        Err(Stop::Error(msg)) => return usage_error(&usage(cmd), &msg),
    };
    // A crash inside one source is reported in the brief, not on the console.
    std::panic::set_hook(Box::new(|_| {}));
    let app = App::desktop();
    platform::seed_config(&app);
    (cmd.run)(&app, &args).unwrap_or_else(|e| {
        match e.downcast_ref::<ConfigError>() {
            Some(e) => say!("{e}"),
            None => app.log(&format!("ERROR: {e}")),
        }
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn try_parse(line: &[&str]) -> Result<Parsed, Stop> {
        let cmd = COMMANDS.iter().find(|c| c.name == line[0]).unwrap();
        parse(cmd, &line[1..].iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn options_mix_with_places() {
        let a =
            try_parse(&["setup", "--country=GB", "Newcastle upon Tyne", "--pick", "1"]).unwrap();
        assert_eq!(a.get("city"), Some("Newcastle upon Tyne"));
        assert_eq!(a.get("--country"), Some("GB"));
        assert_eq!(a.int("--pick"), Some(1));
        assert!(try_parse(&["run", "--force"]).unwrap().flag("--force"));
        assert!(!try_parse(&["run"]).unwrap().flag("--force"));
    }

    #[test]
    fn an_unambiguous_start_is_enough() {
        assert!(try_parse(&["run", "--f"]).unwrap().flag("--force"));
        let e = try_parse(&["sources", "list", "--max", "3"]).unwrap_err();
        assert!(matches!(e, Stop::Error(m) if m.contains("--max-items, --max-age")));
    }

    #[test]
    fn mistakes_are_refused() {
        for bad in [
            &["run", "--nope"][..],
            &["run", "extra"],
            &["run", "--force=yes"],
            &["sources"],
            &["sources", "explode"],
            &["setup", "--pick", "x"],
            &["setup", "--wind", "furlongs"],
            &["setup", "--country"],
            &["setup", "--country", "--pick", "1"],
            &["setup", "--country", "-x"],
        ] {
            assert!(matches!(try_parse(bad), Err(Stop::Error(_))), "{bad:?}");
        }
        assert_eq!(try_parse(&["run", "-h"]).unwrap_err(), Stop::Help);
        assert_eq!(try_parse(&["setup", "Leeds", "--pick", "-1"]).unwrap().int("--pick"), Some(-1));
    }
}

//! The optional engine: Claude writes the prose from data already collected.
//!
//! It is a writer, not a researcher. Nothing is searched for, so the run stays
//! fast and cheap and no headline can be invented.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use chrono::NaiveDate;
use serde_json::Value;

use crate::config::{self, Config, plain, truthy};
use crate::dates::{full_day, now_hhmm};
use crate::platform::{App, user_home};
use crate::process;
use crate::sources::{self, Sections};
use crate::text::is_ws;

/// Added to whatever prompt.md says, so the output always has the same shape.
const OUTPUT_CONTRACT: &str = "
--- OUTPUT CONTRACT (from the Daily Brief runner, not the user) ---
Respond with GitHub-flavored Markdown and nothing else. Specifically:
- The FIRST line must be exactly `TLDR: <one sentence, at most 110 characters>`.
- Then one blank line, then the brief itself.
- No preamble, no \"here is your brief\", no sign-off, no follow-up questions.
- Do not wrap the whole response in a code fence.
- Prefer `##` for section headings; keep the whole brief scannable in one screen
  or two. Use bullets over paragraphs. Bold the things that need a decision.
- If a tool call fails or a source is unavailable, say so in one short bullet
  under a `## Gaps` heading rather than guessing or inventing detail.
";

const NOT_SIGNED_IN: &str =
    "The claude CLI is not signed in. Run `claude setup-token` in a terminal.";

pub struct Written {
    pub markdown: String,
    pub cost_usd: Option<f64>,
}

/// A credential for the engine: how we have it, and the CLI if it was looked up.
pub struct Credential {
    pub how: String,
    cli: Option<PathBuf>,
}

fn has_api_key() -> bool {
    env::var_os("ANTHROPIC_API_KEY").is_some_and(|k| !k.is_empty())
}

pub fn credential(app: &App, cfg: &Config) -> Option<Credential> {
    if has_api_key() {
        return Some(Credential { how: "ANTHROPIC_API_KEY".into(), cli: None });
    }
    let cli = find_cli(cfg)?;
    let method = signed_in(app, &cli)?;
    Some(Credential { how: format!("claude CLI ({method})"), cli: Some(cli) })
}

fn find_cli(cfg: &Config) -> Option<PathBuf> {
    let configured = config::text(cfg, "claude_path");
    if !matches!(configured, "" | "auto") && Path::new(configured).exists() {
        return Some(configured.into());
    }
    let programs = env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default();
    which("claude").or_else(|| {
        [user_home().join(".local/bin/claude.exe"), programs.join("Programs/claude/claude.exe")]
            .into_iter()
            .find(|p| p.exists())
    })
}

/// Look a program up on PATH.
fn which(name: &str) -> Option<PathBuf> {
    let names: Vec<String> = if cfg!(windows) {
        let exts = env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        exts.split(';').map(|ext| format!("{name}{ext}")).collect()
    } else {
        vec![name.into()]
    };
    env::split_paths(&env::var_os("PATH")?)
        .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
        .find(|p| is_program(p))
}

#[cfg(unix)]
fn is_program(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_program(p: &Path) -> bool {
    p.is_file()
}

/// How the CLI is signed in, or `None` when it says that it is not.
fn signed_in(app: &App, cli: &Path) -> Option<String> {
    let mut cmd = Command::new(cli);
    let checked = process::run(cmd.args(["auth", "status"]), "", Duration::from_secs(60))
        .map_err(|e| e.to_string())
        .and_then(|out| match out.stdout.trim() {
            "" => Ok(Value::Null),
            text => serde_json::from_str(text).map_err(|e| e.to_string()),
        });
    match checked {
        Ok(v) => {
            truthy(v.get("loggedIn")).then(|| v.get("authMethod").map_or("unknown".into(), plain))
        }
        Err(e) => {
            // An unclear answer must not block the run; the real call decides.
            app.log(&format!("WARN: auth status check inconclusive ({e})"));
            Some("unknown".into())
        }
    }
}

fn prompt(
    app: &App,
    cfg: &Config,
    secs: &Sections,
    notices: &[String],
    today: NaiveDate,
) -> String {
    let data = serde_json::to_string_pretty(&sources::to_json(secs)).unwrap_or_default();
    let mut out = format!(
        "Today is {}, local time {}.

Below is TODAY'S DATA, already fetched from live sources. Write my daily brief
using ONLY this data. Do not search, do not add facts, do not invent headlines.

```json
{data}
```

Rules:
- A section with status \"failed\" MUST be reported as unavailable, with its reason.
  Never silently omit it -- a broken section and a quiet one must not look alike.
- A section with status \"empty\" genuinely has nothing to report; say so in a few words.
- Keep the whole brief to roughly one screen. Headlines only, no summaries of articles.
- Keep every link as a markdown link to the exact url given.
- End with a `---` rule and a one-line source count.",
        full_day(today),
        now_hhmm(),
    );
    if !notices.is_empty() {
        out += "\n\nLead with these warnings, prominently:";
        out.extend(notices.iter().map(|n| format!("\n- {n}")));
    }
    let style = match config::text(cfg, "prompt_file") {
        "" => String::new(),
        file => fs::read_to_string(app.home.join(file)).unwrap_or_default(),
    };
    let style = style.trim_start_matches('\u{feff}').trim_matches(is_ws);
    if !style.is_empty() {
        out += "\n\nStyle preferences from the user:\n\n";
        out += style;
    }
    out
}

/// `known` is a credential that was already checked, so it is not asked for twice.
pub fn write(
    app: &App,
    cfg: &Config,
    secs: &Sections,
    notices: &[String],
    today: NaiveDate,
    known: Option<Credential>,
) -> Result<Written, String> {
    let checked = known.is_some() || has_api_key();
    let cli = known
        .and_then(|c| c.cli)
        .or_else(|| find_cli(cfg))
        .ok_or("Could not find the `claude` executable. Set \"claude_path\" in config.json.")?;
    if !checked && signed_in(app, &cli).is_none() {
        return Err(NOT_SIGNED_IN.into());
    }

    let tools = config::strings(cfg, "tools").join(",");
    let model = cfg.get("model").map(plain).unwrap_or_default();
    let mut cmd = Command::new(&cli);
    cmd.args(["-p", "--output-format", "json", "--no-session-persistence"]);
    if !model.is_empty() {
        cmd.args(["--model", &model]);
    }
    if !tools.is_empty() {
        cmd.args(["--tools", &tools, "--allowedTools", &tools]);
    }
    let dirs = config::strings(cfg, "add_dirs");
    if !dirs.is_empty() {
        cmd.arg("--add-dir").args(dirs);
    }
    if truthy(cfg.get("max_budget_usd")) {
        cmd.args(["--max-budget-usd", &plain(&cfg["max_budget_usd"])]);
    }
    cmd.args(["--append-system-prompt", OUTPUT_CONTRACT]);
    cmd.args(config::strings(cfg, "extra_args"));

    let workspace = app.home.join("workspace");
    fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
    let shown = if tools.is_empty() { "default" } else { &tools };
    app.log(&format!("Invoking: {} -p --model {model} (tools: {shown})", cli.display()));
    let limit = config::int(cfg, "timeout_seconds", 900).max(0) as u64;
    let input = prompt(app, cfg, secs, notices, today);
    let out = process::run(cmd.current_dir(&workspace), &input, Duration::from_secs(limit))
        .map_err(|e| format!("claude {e}"))?;

    if !out.ok {
        let said = if out.stderr.is_empty() { &out.stdout } else { &out.stderr }.trim();
        let start = said.char_indices().rev().nth(1499).map_or(0, |(i, _)| i);
        let code = out.code.map_or("on a signal".into(), |c| c.to_string());
        return Err(explain(&said[start..], |d| format!("claude exited {code}.\n\n{d}")));
    }
    let raw = out.stdout.trim();
    let mut written = Written { markdown: raw.to_owned(), cost_usd: None };
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(reply)) => {
            let result = reply.get("result").map(plain).unwrap_or_default();
            if truthy(reply.get("is_error")) {
                let detail = if result.is_empty() { crate::text::clip(raw, 1500) } else { &result };
                return Err(explain(detail, |d| format!("claude reported an error: {d}")));
            }
            written.markdown = result.trim().to_owned();
            written.cost_usd = reply.get("total_cost_usd").and_then(Value::as_f64);
        }
        Ok(_) => {}
        Err(_) => app.log("WARN: --output-format json did not return JSON; using raw stdout"),
    }
    if written.markdown.is_empty() {
        return Err("claude returned an empty brief.".into());
    }
    Ok(written)
}

/// A sign-in problem gets the message that says how to fix it.
fn explain(detail: &str, otherwise: impl Fn(&str) -> String) -> String {
    let low = detail.to_lowercase();
    if ["authenticate", "oauth", "not logged in"].iter().any(|s| low.contains(s)) {
        return NOT_SIGNED_IN.into();
    }
    otherwise(detail)
}

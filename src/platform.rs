//! Where the brief lives and how it reaches the user, on each platform.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::dates;
use crate::process;

/// One installation: its data directory, and whether it is the phone app.
pub struct App {
    pub home: PathBuf,
    /// The app draws its own bar and posts its own notification.
    pub android: bool,
}

/// Print a line, ignoring a closed pipe or a missing console.
#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

impl App {
    pub fn desktop() -> App {
        App { home: app_home(), android: false }
    }

    pub fn config_path(&self) -> PathBuf {
        self.home.join("config.json")
    }
    pub fn briefs(&self) -> PathBuf {
        self.home.join("briefs")
    }
    pub fn latest(&self) -> PathBuf {
        self.briefs().join("latest.html")
    }
    pub fn state_path(&self) -> PathBuf {
        self.home.join("state.json")
    }
    pub fn log_path(&self) -> PathBuf {
        self.home.join("logs").join("dailybrief.log")
    }
    pub fn icon_png(&self) -> PathBuf {
        self.home.join("icon.png")
    }
    pub fn icon_ico(&self) -> PathBuf {
        self.home.join("icon.ico")
    }

    /// Append to the log and echo to the console. Never fails a run.
    pub fn log(&self, msg: &str) {
        let line = format!("[{}] {msg}\n", dates::now().format("%Y-%m-%d %H:%M:%S"));
        let _ = self.append_log(&line);
        let _ = io::stdout().write_all(line.as_bytes());
    }

    fn append_log(&self, line: &str) -> io::Result<()> {
        let path = self.log_path();
        fs::create_dir_all(self.home.join("logs"))?;
        if fs::metadata(&path).is_ok_and(|m| m.len() > 512 * 1024) {
            let text = String::from_utf8_lossy(&fs::read(&path)?).into_owned();
            let lines: Vec<&str> = text.lines().collect();
            fs::write(&path, lines[lines.len().saturating_sub(1500)..].join("\n") + "\n")?;
        }
        OpenOptions::new().create(true).append(true).open(&path)?.write_all(line.as_bytes())
    }
}

/// Write so that a reader, or a killed process, never sees half a file.
pub fn write_atomic(path: &Path, data: impl AsRef<[u8]>) -> io::Result<()> {
    // The thread is part of the name because on a phone the Refresh button and
    // the daily job share a process.
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.{:?}.tmp", std::process::id(), std::thread::current().id()));
    let tmp = PathBuf::from(tmp);
    let result = fs::write(&tmp, data).and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// The folder this program runs from.
pub fn exe_dir() -> PathBuf {
    env::current_exe()
        .ok()
        .map(|p| if cfg!(windows) { p } else { p.canonicalize().unwrap_or(p) })
        .and_then(|p| p.parent().map(Path::to_owned))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn user_home() -> PathBuf {
    env::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// The directory holding config.json, briefs, logs and state.
///
/// Everything sits beside the program when that folder is the user's own: any
/// Windows install, an unpacked release, or a checkout. A program in a shared
/// `bin` keeps its data where XDG says instead.
fn app_home() -> PathBuf {
    if let Some(home) = env::var_os("DAILYBRIEF_HOME").filter(|h| !h.is_empty()) {
        let home = PathBuf::from(home);
        return match home.strip_prefix("~") {
            Ok(rest) => user_home().join(rest),
            Err(_) => home,
        };
    }
    let here = exe_dir();
    let built = here.parent().filter(|p| p.ends_with("target")).and_then(Path::parent);
    if let Some(folder) = [Some(&*here), built].into_iter().flatten().find(|d| self_contained(d)) {
        return folder.to_owned();
    }
    if cfg!(windows) {
        return here;
    }
    env::var_os("XDG_DATA_HOME")
        .filter(|d| !d.is_empty())
        .map_or_else(|| user_home().join(".local/share"), PathBuf::from)
        .join("dailybrief")
}

fn self_contained(dir: &Path) -> bool {
    let ours = ["config.json", "config.example.json"].iter().any(|f| dir.join(f).exists());
    let shared = ["/usr", "/opt", "/nix/store"].iter().any(|p| dir.starts_with(p));
    ours && !shared && writable(dir)
}

#[cfg(unix)]
fn writable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes());
    // SAFETY: the path is a valid C string that outlives the call.
    path.is_ok_and(|p| unsafe { libc::access(p.as_ptr(), libc::W_OK) } == 0)
}

#[cfg(not(unix))]
fn writable(_: &Path) -> bool {
    true
}

/// Show a desktop notification. False means the user was not told.
pub fn notify(app: &App, title: &str, body: &str, attribution: &str) -> bool {
    if app.android {
        // Kotlin posts it, where the channel and the tap target live.
        return false;
    }
    #[cfg(windows)]
    return match crate::windows::toast(app, title, body, attribution) {
        Ok(()) => true,
        Err(e) => {
            app.log(&format!("WARN: toast failed: {e}"));
            false
        }
    };
    #[cfg(not(windows))]
    {
        let _ = attribution;
        cfg!(target_os = "linux") && notify_send(app, title, body)
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn notify_send(app: &App, title: &str, body: &str) -> bool {
    let mut cmd = Command::new("notify-send");
    cmd.args(["--app-name=Daily Brief", "--urgency=normal"]);
    if let Ok(icon) = app.icon_png().canonicalize() {
        cmd.arg(format!("--icon={}", icon.display()));
    }
    cmd.args([title, body]);
    let problem = match process::run(&mut cmd, "", Duration::from_secs(20)) {
        Ok(out) if out.ok => return true,
        Ok(out) => format!("notify-send failed: {}", crate::text::clip(out.stderr.trim(), 200)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            "notify-send not found (install libnotify for desktop notifications)".into()
        }
        Err(e) => format!("notify-send could not run: {e}"),
    };
    app.log(&format!("WARN: {problem}"));
    false
}

/// Open a file with the desktop's default handler.
pub fn open_path(app: &App, target: &Path) {
    #[cfg(windows)]
    let result = crate::windows::open(target);
    #[cfg(not(windows))]
    let result = {
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        let null = std::process::Stdio::null;
        Command::new(opener).arg(target).stdout(null()).stderr(null()).spawn().map(drop)
    };
    match result {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            app.log("WARN: no handler found to open the brief (is xdg-utils installed?)");
        }
        Err(e) => app.log(&format!("WARN: could not open the brief: {e}")),
    }
}

/// Give a packaged Linux install a config to edit on its first run.
pub fn seed_config(app: &App) {
    const EXAMPLE: &str = "/usr/share/doc/dailybrief/config.example.json";
    let target = app.config_path();
    if cfg!(target_os = "linux") && !target.exists() && Path::new(EXAMPLE).exists() {
        let copied = fs::create_dir_all(&app.home).and_then(|()| fs::copy(EXAMPLE, &target));
        if copied.is_ok() {
            eprintln!(
                "Created {} from the example.\n\
                 Set your city in it, then run: dailybrief run --open",
                target.display()
            );
        }
    }
}

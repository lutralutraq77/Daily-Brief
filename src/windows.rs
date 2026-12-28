//! What only Windows needs: toasts, `dailybrief:` links, shortcuts and the
//! scheduled task. All of it is for the current user, so nothing here asks for
//! administrator rights, and `uninstall` removes everything `install` made.

use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use chrono::{NaiveTime, TimeDelta};
use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, IPersistFile,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    ShellExecuteW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{GUID, HSTRING, Interface, PCWSTR, w};
use windows_registry::CURRENT_USER;

use crate::commands::{self, Outcome};
use crate::dates::today;
use crate::platform::{App, exe_dir};
use crate::process;
use crate::say;
use crate::text::esc;

pub const TASK_NAME: &str = "Daily Brief";

const AUMID: &str = "Local.DailyBrief";
/// PowerShell's identity, which every PC has. Without `install` a toast still
/// appears, under that name.
const FALLBACK_AUMID: &str =
    r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe";
const IDENTITY_KEY: &str = r"Software\Classes\AppUserModelId\Local.DailyBrief";
const LINK_KEY: &str = r"Software\Classes\dailybrief";
const COMMAND_KEY: &str = r"Software\Classes\dailybrief\shell\open\command";
const WINDOWLESS: &str = "DailyBriefw.exe";

/// Show a toast that opens the brief when clicked.
pub fn toast(app: &App, title: &str, body: &str, attribution: &str) -> windows::core::Result<()> {
    let mut image = String::new();
    if let Some(icon) = std::path::absolute(app.icon_png()).ok().filter(|p| p.exists()) {
        let uri = format!("file:///{}", icon.to_string_lossy().replace('\\', "/"));
        let uri = esc(&uri);
        image = format!(r#"<image placement="appLogoOverride" hint-crop="circle" src="{uri}"/>"#);
    }
    let xml = format!(
        r#"<toast launch="dailybrief:open" activationType="protocol" duration="long"><visual><binding template="ToastGeneric"><text>{}</text><text hint-maxLines="4">{}</text>{image}<text placement="attribution">{}</text></binding></visual><audio src="ms-winsoundevent:Notification.Default"/></toast>"#,
        esc(title),
        esc(body),
        esc(attribution)
    );
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml))?;
    let show = |identity: &str| {
        let toast = ToastNotification::CreateToastNotification(&doc)?;
        toast.SetTag(&HSTRING::from("dailybrief"))?;
        toast.SetGroup(&HSTRING::from("dailybrief"))?;
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(identity))?.Show(&toast)
    };
    show(AUMID).or_else(|_| show(FALLBACK_AUMID))?;
    // It is handed over in the background, and is lost if we exit first.
    std::thread::sleep(Duration::from_millis(100));
    Ok(())
}

/// Open a file with its default program.
pub fn open(path: &Path) -> io::Result<()> {
    let path = HSTRING::from(path);
    // SAFETY: every string outlives the call.
    let code =
        unsafe { ShellExecuteW(None, w!("open"), &path, None, None, SW_SHOWNORMAL) }.0 as usize;
    if code > 32 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// The program without a console window, or this one if it stands alone.
fn windowless() -> io::Result<PathBuf> {
    let path = exe_dir().join(WINDOWLESS);
    if path.exists() { Ok(path) } else { std::env::current_exe() }
}

fn link_command(program: &Path) -> String {
    format!(r#""{}" protocol "%1""#, program.display())
}

fn register_links(command: &str) -> windows_registry::Result<()> {
    let key = CURRENT_USER.create(LINK_KEY)?;
    key.set_string("", "URL:Daily Brief")?;
    key.set_string("URL Protocol", "")?;
    CURRENT_USER.create(COMMAND_KEY)?.set_string("", command)
}

/// Make toast clicks and the Refresh button work for a copy that was unzipped but
/// never installed. A handler that is not one of ours is left alone.
pub fn register_links_if_missing(app: &App) {
    let program = exe_dir().join(WINDOWLESS);
    if !program.exists() {
        return;
    }
    let command = link_command(&program);
    let current = CURRENT_USER.open(COMMAND_KEY).and_then(|k| k.get_string("")).unwrap_or_default();
    if current == command || !(current.is_empty() || current.contains(WINDOWLESS)) {
        return;
    }
    if let Err(e) = register_links(&command) {
        app.log(&format!("WARN: could not register the dailybrief: link handler ({e})"));
    }
}

fn shortcut_in(folder: &GUID) -> windows::core::Result<PathBuf> {
    // SAFETY: the returned string is copied before it is freed, once.
    unsafe {
        let raw = SHGetKnownFolderPath(folder, KF_FLAG_DEFAULT, None)?;
        let path = raw.to_hstring();
        CoTaskMemFree(Some(raw.0.cast()));
        Ok(PathBuf::from(path.to_os_string()).join("Daily Brief.lnk"))
    }
}

fn create_shortcut(app: &App, program: &Path, link: &Path) -> windows::core::Result<()> {
    if let Some(dir) = link.parent() {
        let _ = fs::create_dir_all(dir);
    }
    // SAFETY: COM is initialised on this thread, and every string outlives its call.
    unsafe {
        // Already initialised is as good as initialised.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        shell.SetPath(&HSTRING::from(program))?;
        shell.SetArguments(w!("open"))?;
        shell.SetWorkingDirectory(&HSTRING::from(app.home.as_path()))?;
        shell.SetDescription(w!("Open today's daily brief"))?;
        shell.SetIconLocation(&HSTRING::from(app.icon_ico().as_path()), 0)?;
        shell.cast::<IPersistFile>()?.Save(PCWSTR(HSTRING::from(link).as_ptr()), true)
    }
}

pub fn install(app: &App, time: &str, task: Option<&str>, desktop: bool) -> Outcome {
    let Some(at) = NaiveTime::parse_from_str(time, "%H:%M").ok().filter(|_| time.len() == 5) else {
        say!("--time must be 24-hour HH:MM, e.g. 07:30 (got '{time}')");
        return Ok(1);
    };
    let program = windowless()?;
    commands::write_icons(app)?;

    create_shortcut(app, &program, &shortcut_in(&FOLDERID_Programs)?)?;
    say!("Shortcut    : Start Menu -> 'Daily Brief'");
    if desktop {
        create_shortcut(app, &program, &shortcut_in(&FOLDERID_Desktop)?)?;
        say!("Shortcut    : Desktop -> 'Daily Brief'");
    }

    let identity = CURRENT_USER.create(IDENTITY_KEY)?;
    identity.set_string("DisplayName", "Daily Brief")?;
    identity.set_string("IconUri", app.icon_png().to_string_lossy())?;
    identity.set_u32("ShowInSettings", 1)?;
    say!("Toast id    : {AUMID}  (registered)");

    let command = link_command(&program);
    register_links(&command)?;
    say!("Click opens : dailybrief:<verb> -> {command}");

    match task {
        None => say!("Task        : skipped (--skip-task)"),
        Some(name) => {
            schedule(app, &program, name, at)?;
            say!("Task        : '{name}' daily at {time}{}", next_run(name));
            say!("              Plus a logon trigger, so a day the PC was off at {time} still");
            say!("              gets its brief. It no-ops when today's already exists.");
        }
    }
    say!("\nInstalled. Useful commands:");
    say!("  DailyBrief.exe setup \"Your City\"    # set the location");
    say!("  DailyBrief.exe run --force --open   # generate one right now");
    say!("  DailyBrief.exe status               # config and last run");
    say!("  DailyBrief.exe open                 # reopen the latest brief");
    if let Some(name) = task {
        say!("  schtasks /Run /TN \"{name}\"     # test the scheduled path");
    }
    Ok(0)
}

fn schtasks(args: &[&str]) -> io::Result<process::Output> {
    process::run(Command::new("schtasks.exe").args(args), "", Duration::from_secs(60))
}

fn schedule(app: &App, program: &Path, name: &str, at: NaiveTime) -> Result<(), Box<dyn Error>> {
    let var = |name| std::env::var(name).unwrap_or_default();
    let user = format!(r"{}\{}", var("USERDOMAIN"), var("USERNAME"));
    let xml = task_xml(&program.to_string_lossy(), &app.home.to_string_lossy(), &user, at);
    // Task Scheduler expects the encoding its own exports use.
    let bytes: Vec<u8> =
        format!("\u{feff}{xml}").encode_utf16().flat_map(u16::to_le_bytes).collect();
    let file = app.home.join("task.xml");
    fs::write(&file, bytes)?;
    let made = schtasks(&["/Create", "/TN", name, "/XML", &file.to_string_lossy(), "/F"]);
    let _ = fs::remove_file(&file);
    let made = made?;
    if !made.ok {
        let why = if made.stderr.trim().is_empty() { made.stdout } else { made.stderr };
        return Err(format!("the task could not be scheduled: {}", why.trim()).into());
    }
    Ok(())
}

/// ` (next run ...)`, as Task Scheduler itself reports it, or nothing.
fn next_run(name: &str) -> String {
    let asked = schtasks(&["/Query", "/TN", name, "/FO", "CSV", "/NH"]).ok().filter(|o| o.ok);
    let line = asked.map(|o| o.stdout).unwrap_or_default();
    // "\Daily Brief","29/12/2026 08:00:00","Ready"
    match line.trim().split("\",\"").nth(1) {
        Some(when) if when.starts_with(|c: char| c.is_ascii_digit()) => {
            format!(" (next run {when})")
        }
        _ => String::new(),
    }
}

/// A daily run with two retries, and one after logon.
///
/// StartWhenAvailable is meant to catch up a run the PC slept through, but it does
/// not fire after an unexpected shutdown, so the logon trigger is the real safety
/// net. The extra runs cost nothing: `run` skips a day that has its brief.
fn task_xml(program: &str, folder: &str, user: &str, at: NaiveTime) -> String {
    let today = today();
    let daily = |hours| {
        let start = (today.and_time(at) + TimeDelta::hours(hours)).format("%Y-%m-%dT%H:%M:%S");
        format!(
            "<CalendarTrigger><StartBoundary>{start}</StartBoundary>\
             <ScheduleByDay><DaysInterval>1</DaysInterval></ScheduleByDay></CalendarTrigger>"
        )
    };
    let (program, folder, user) = (esc(program), esc(folder), esc(user));
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Generates the daily brief and shows a toast.</Description>
  </RegistrationInfo>
  <Triggers>
    {}
    {}
    {}
    <LogonTrigger><UserId>{user}</UserId><Delay>PT3M</Delay></LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RestartOnFailure><Interval>PT5M</Interval><Count>2</Count></RestartOnFailure>
    <ExecutionTimeLimit>PT30M</ExecutionTimeLimit>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{program}</Command>
      <Arguments>run</Arguments>
      <WorkingDirectory>{folder}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
        daily(0),
        daily(1),
        daily(4)
    )
}

/// Undo `install`. Briefs, logs and settings stay unless `purge` is set.
pub fn uninstall(app: &App, task: &str, purge: bool) -> Outcome {
    if schtasks(&["/Query", "/TN", task]).is_ok_and(|out| out.ok) {
        let out = schtasks(&["/Delete", "/TN", task, "/F"])?;
        match out.ok {
            true => say!("Removed scheduled task '{task}'"),
            false => say!("Could not remove scheduled task '{task}': {}", out.stderr.trim()),
        }
    } else {
        say!("No scheduled task '{task}' found");
    }
    for folder in [&FOLDERID_Programs, &FOLDERID_Desktop] {
        let link = shortcut_in(folder)?;
        if fs::remove_file(&link).is_ok() {
            say!("Removed shortcut {}", link.display());
        }
    }
    for key in [IDENTITY_KEY, LINK_KEY] {
        if CURRENT_USER.open(key).is_ok() {
            CURRENT_USER.remove_tree(key)?;
            say!(r"Removed HKCU\{key}");
        }
    }
    if purge {
        for name in ["briefs", "logs", "workspace", "cache", "state.json", "icon.png"] {
            let path = app.home.join(name);
            let gone =
                if path.is_dir() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) };
            if gone.is_ok() {
                say!("Purged {}", path.display());
            }
        }
    } else {
        say!("Briefs and logs left in place (pass --purge to delete them).");
    }
    say!(
        "Done. The program files are still in {}: delete the folder to finish.",
        exe_dir().display()
    );
    Ok(0)
}

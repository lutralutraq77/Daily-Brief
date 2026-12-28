//! Running a child process with input, captured output and a time limit.

use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

pub struct Output {
    pub ok: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Keep a child from flashing a console window when we have none of our own.
pub fn quiet(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

pub fn run(cmd: &mut Command, input: &str, timeout: Duration) -> io::Result<Output> {
    let mut child =
        quiet(cmd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;

    // Each pipe gets its own thread: a child that fills one while we wait on
    // another would otherwise never finish.
    let mut stdin = child.stdin.take();
    let input = input.to_owned();
    thread::spawn(move || stdin.as_mut().map(|s| s.write_all(input.as_bytes())));
    let (tx, rx) = mpsc::channel();
    let drain = |mut pipe: Box<dyn Read + Send>, stdout: bool| {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            let _ = tx.send((stdout, String::from_utf8_lossy(&buf).into_owned()));
        });
    };
    drain(Box::new(child.stdout.take().expect("piped")), true);
    drain(Box::new(child.stderr.take().expect("piped")), false);

    let end = std::time::Instant::now() + timeout;
    let (mut stdout, mut stderr) = (String::new(), String::new());
    for _ in 0..2 {
        match rx.recv_timeout(end.saturating_duration_since(std::time::Instant::now())) {
            Ok((true, s)) => stdout = s,
            Ok((false, s)) => stderr = s,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let secs = timeout.as_secs();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("timed out after {secs} seconds"),
                ));
            }
        }
    }
    let status = child.wait()?;
    Ok(Output { ok: status.success(), code: status.code(), stdout, stderr })
}

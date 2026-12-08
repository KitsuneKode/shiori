use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use kura_ui::launch::{find_on_path, resolve_kura, serve_argv};
use kura_ui::protocol::{Message, parse_line};
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

pub struct Backend {
    child: Child,
    stdin: Option<ChildStdin>,
}

impl Backend {
    pub fn spawn() -> std::io::Result<(Backend, UnboundedReceiver<Message>)> {
        let exe = std::env::current_exe().ok();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let kura = resolve_kura(exe.as_deref(), home.as_deref(), Path::is_file);
        let setpriv = find_on_path(
            "setpriv",
            std::env::var_os("PATH").as_deref(),
            Path::is_file,
        );
        let argv = serve_argv(&kura, setpriv.as_deref());
        let mut child = Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("no stdout"))?;
        let (tx, rx) = unbounded();
        std::thread::Builder::new()
            .name("kura-serve".into())
            .spawn(move || pump(stdout, tx))?;
        Ok((Backend { child, stdin }, rx))
    }

    pub fn send(&mut self, line: &str) {
        let failed = self.stdin.as_mut().is_some_and(|s| {
            s.write_all(line.as_bytes())
                .and_then(|()| s.flush())
                .is_err()
        });
        if failed {
            self.stdin = None;
        }
    }

    pub fn shutdown(mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_millis(400);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn pump(stdout: std::process::ChildStdout, tx: UnboundedSender<Message>) {
    for line in BufReader::new(stdout).lines() {
        let Ok(line) = line else { break };
        if let Some(msg) = parse_line(&line)
            && tx.unbounded_send(msg).is_err()
        {
            break;
        }
    }
}

pub fn spawn_detached(program: &OsStr, args: &[&OsStr]) -> bool {
    let child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match child {
        Ok(mut c) => {
            std::thread::spawn(move || c.wait());
            true
        }
        Err(_) => false,
    }
}

pub fn run_quiet(program: &str, args: &[&OsStr]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

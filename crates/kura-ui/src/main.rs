mod app;
mod backend;
mod input;

use futures::channel::mpsc::{UnboundedSender, unbounded};
use kura_ui::launch::{Command, parse_args, socket_path};
use std::io::Write;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

static SOCKET: OnceLock<PathBuf> = OnceLock::new();
static RELEASED: AtomicBool = AtomicBool::new(false);

fn uid() -> u32 {
    std::fs::metadata("/proc/self")
        .map(|m| std::os::unix::fs::MetadataExt::uid(&m))
        .unwrap_or(0)
}

fn signal_running(sock: &Path) -> bool {
    match UnixStream::connect(sock) {
        Ok(mut s) => {
            let _ = s.write_all(b"toggle\n");
            true
        }
        Err(_) => false,
    }
}

pub fn release_socket() {
    if RELEASED.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Some(sock) = SOCKET.get() {
        let _ = std::fs::remove_file(sock);
    }
}

fn listen(sock: &Path, toggles: UnboundedSender<()>) -> Option<()> {
    let _ = std::fs::remove_file(sock);
    let listener = UnixListener::bind(sock).ok()?;
    std::thread::Builder::new()
        .name("kura-toggle".into())
        .spawn(move || {
            for conn in listener.incoming() {
                drop(conn);
                if toggles.unbounded_send(()).is_err() {
                    break;
                }
            }
        })
        .ok()?;
    Some(())
}

fn on_signals() {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    let Ok(mut signals) = signal_hook::iterator::Signals::new([SIGTERM, SIGINT, SIGHUP]) else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("kura-signals".into())
        .spawn(move || {
            if let Some(sig) = signals.forever().next() {
                release_socket();
                std::process::exit(128 + sig);
            }
        });
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if parse_args(&args) == Command::Help {
        eprintln!("kura-ui [toggle]   open the kura finder, or close it if it is open");
        return ExitCode::from(2);
    }

    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let sock = socket_path(runtime.as_deref(), uid());
    if signal_running(&sock) {
        return ExitCode::SUCCESS;
    }
    let (toggle_tx, toggle_rx) = unbounded();
    if listen(&sock, toggle_tx).is_none() {
        return if signal_running(&sock) {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let _ = SOCKET.set(sock);
    on_signals();

    app::run(toggle_rx);
    release_socket();
    ExitCode::SUCCESS
}

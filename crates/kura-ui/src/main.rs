mod app;
mod backend;

use gtk4::{gio, glib, prelude::*};
use kura_ui::launch::{Command, parse_args, socket_path};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn uid() -> u32 {
    std::fs::metadata("/proc/self").map(|m| std::os::unix::fs::MetadataExt::uid(&m)).unwrap_or(0)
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

fn listen(sock: &Path) -> Option<gio::SocketService> {
    let _ = std::fs::remove_file(sock);
    let service = gio::SocketService::new();
    let addr = gio::UnixSocketAddress::new(sock);
    service
        .add_address(&addr, gio::SocketType::Stream, gio::SocketProtocol::Default, None::<&glib::Object>)
        .ok()?;
    Some(service)
}

struct SocketGuard(PathBuf);

impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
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
    let Some(service) = listen(&sock) else {
        return if signal_running(&sock) { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    };
    let _guard = SocketGuard(sock);

    let application = gtk4::Application::builder()
        .application_id("dev.kuwai.kura")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();

    let holder: std::rc::Rc<std::cell::RefCell<Option<std::rc::Rc<app::App>>>> = Default::default();
    application.connect_activate(move |gtk_app| {
        if holder.borrow().is_some() {
            return;
        }
        let ui = app::App::build(gtk_app);
        *holder.borrow_mut() = Some(ui.clone());
        let weak = std::rc::Rc::downgrade(&ui);
        service.connect_incoming(move |_, _, _| {
            if let Some(ui) = weak.upgrade() {
                ui.close();
            }
            false
        });
        service.start();
    });

    let code = application.run_with_args::<&str>(&[]);
    if code == glib::ExitCode::SUCCESS { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

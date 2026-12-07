use gtk4::{gio, glib, prelude::*};
use kura_ui::launch::{find_on_path, resolve_kura, serve_argv};
use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

pub struct Backend {
    proc: gio::Subprocess,
    stdin: gio::OutputStream,
}

impl Backend {
    pub fn spawn(on_line: impl Fn(&str) + 'static, on_exit: impl FnOnce() + 'static) -> Result<Backend, glib::Error> {
        let exe = std::env::current_exe().ok();
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let kura = resolve_kura(exe.as_deref(), home.as_deref(), Path::is_file);
        let setpriv = find_on_path("setpriv", std::env::var_os("PATH").as_deref(), Path::is_file);
        let argv = serve_argv(&kura, setpriv.as_deref());
        let refs: Vec<&OsStr> = argv.iter().map(|a| a.as_os_str()).collect();
        let proc = gio::Subprocess::newv(
            &refs,
            gio::SubprocessFlags::STDIN_PIPE | gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE,
        )?;
        let (Some(stdin), Some(stdout)) = (proc.stdin_pipe(), proc.stdout_pipe()) else {
            proc.force_exit();
            return Err(glib::Error::new(gio::IOErrorEnum::BrokenPipe, "no pipes"));
        };
        let reader = gio::DataInputStream::new(&stdout);
        glib::spawn_future_local(async move {
            while let Ok(Some(line)) = reader.read_line_utf8_future(glib::Priority::DEFAULT).await {
                on_line(line.as_str());
            }
            on_exit();
        });
        Ok(Backend { proc, stdin })
    }

    pub fn send(&self, line: &str) {
        let _ = self.stdin.write_all(line.as_bytes(), gio::Cancellable::NONE);
    }

    pub async fn shutdown(self) {
        let _ = self.stdin.close(gio::Cancellable::NONE);
        let waited = glib::future_with_timeout(Duration::from_millis(400), self.proc.wait_future()).await;
        if !matches!(waited, Ok(Ok(()))) {
            self.proc.force_exit();
        }
    }
}

pub fn spawn_detached(argv: &[&OsStr]) -> bool {
    gio::Subprocess::newv(argv, gio::SubprocessFlags::STDOUT_SILENCE | gio::SubprocessFlags::STDERR_SILENCE).is_ok()
}

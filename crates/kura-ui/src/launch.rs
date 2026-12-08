use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub fn resolve_kura(
    exe: Option<&Path>,
    home: Option<&Path>,
    exists: impl Fn(&Path) -> bool,
) -> PathBuf {
    if let Some(dir) = exe.and_then(Path::parent) {
        let sibling = dir.join("kura");
        if exists(&sibling) {
            return sibling;
        }
    }
    if let Some(home) = home {
        let local = home.join(".local/bin/kura");
        if exists(&local) {
            return local;
        }
    }
    PathBuf::from("kura")
}

pub fn serve_argv(kura: &Path, setpriv: Option<&Path>) -> Vec<OsString> {
    let mut argv: Vec<OsString> = Vec::with_capacity(7);
    if let Some(sp) = setpriv {
        argv.extend([
            sp.as_os_str().into(),
            "--pdeathsig".into(),
            "TERM".into(),
            "--".into(),
        ]);
    }
    argv.extend([kura.as_os_str().into(), "serve".into(), "--stdio".into()]);
    argv
}

pub fn socket_path(runtime_dir: Option<&Path>, uid: u32) -> PathBuf {
    match runtime_dir {
        Some(d) if d.is_absolute() => d.join("kura-ui.sock"),
        _ => std::env::temp_dir().join(format!("kura-ui-{uid}.sock")),
    }
}

pub fn find_on_path(
    name: &str,
    path_var: Option<&std::ffi::OsStr>,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    std::env::split_paths(path_var?)
        .map(|d| d.join(name))
        .find(|p| exists(p))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Toggle,
    Help,
}

pub fn parse_args(args: &[String]) -> Command {
    match args.first().map(String::as_str) {
        None | Some("toggle") => Command::Toggle,
        _ => Command::Help,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_sibling_then_local_bin_then_path() {
        let exe = Path::new("/opt/kura/bin/kura-ui");
        let home = Path::new("/home/k");
        assert_eq!(
            resolve_kura(Some(exe), Some(home), |_| true),
            PathBuf::from("/opt/kura/bin/kura")
        );
        assert_eq!(
            resolve_kura(Some(exe), Some(home), |p| p.starts_with("/home")),
            PathBuf::from("/home/k/.local/bin/kura")
        );
        assert_eq!(
            resolve_kura(Some(exe), Some(home), |_| false),
            PathBuf::from("kura")
        );
        assert_eq!(resolve_kura(None, None, |_| true), PathBuf::from("kura"));
    }

    #[test]
    fn serve_runs_under_pdeathsig_as_argv() {
        let argv = serve_argv(Path::new("/b/kura x"), Some(Path::new("/usr/bin/setpriv")));
        let s: Vec<_> = argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            s,
            [
                "/usr/bin/setpriv",
                "--pdeathsig",
                "TERM",
                "--",
                "/b/kura x",
                "serve",
                "--stdio"
            ]
        );
        let bare = serve_argv(Path::new("kura"), None);
        assert_eq!(bare, ["kura", "serve", "--stdio"].map(OsString::from));
    }

    #[test]
    fn socket_lives_in_runtime_dir() {
        assert_eq!(
            socket_path(Some(Path::new("/run/user/1000")), 1000),
            PathBuf::from("/run/user/1000/kura-ui.sock")
        );
        assert!(socket_path(Some(Path::new("rel")), 7).ends_with("kura-ui-7.sock"));
        assert!(socket_path(None, 7).ends_with("kura-ui-7.sock"));
    }

    #[test]
    fn finds_binaries_on_path() {
        let p = std::ffi::OsString::from("/a:/b");
        assert_eq!(
            find_on_path("x", Some(&p), |p| p.starts_with("/b")),
            Some(PathBuf::from("/b/x"))
        );
        assert_eq!(find_on_path("x", None, |_| true), None);
    }

    #[test]
    fn args_toggle_by_default() {
        assert_eq!(parse_args(&[]), Command::Toggle);
        assert_eq!(parse_args(&["toggle".into()]), Command::Toggle);
        assert_eq!(parse_args(&["--help".into()]), Command::Help);
    }
}

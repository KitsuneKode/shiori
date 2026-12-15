use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

pub const SECRETS: [&str; 4] = [
    "sk-proj-abcdefghijklmnopqrstuvwx1234",
    "ghp_0123456789abcdefghijABCDEFGHIJ012345",
    "AKIAIOSFODNN7EXAMPLE",
    "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
];

pub struct Sandbox {
    pub root: PathBuf,
}

impl Sandbox {
    pub fn new(tag: &str) -> Sandbox {
        let root = std::env::temp_dir().join(format!("kura-cli-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["home/Documents", "bin", "share", "cache", "state"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let fake = root.join("bin/pdftotext");
        let text = format!(
            "Invoice from Cursor for the Pro plan\nAPI key {}\ntoken {} aws {}\nsession {}\n",
            SECRETS[0], SECRETS[1], SECRETS[2], SECRETS[3]
        );
        fs::write(&fake, format!("#!/bin/sh\ncat <<'EOF'\n{text}EOF\n")).unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        Sandbox { root }
    }

    pub fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    pub fn db(&self) -> PathBuf {
        self.root.join("share/kura/index.db")
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_kura"));
        cmd.args(args)
            .env_clear()
            .env("HOME", self.home())
            .env("XDG_DATA_HOME", self.root.join("share"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.join("bin").display()),
            );
        cmd
    }

    pub fn run(&self, args: &[&str]) -> Output {
        let out = self.command(args).output().unwrap();
        assert!(
            out.status.success(),
            "kura {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    pub fn json(&self, args: &[&str]) -> serde_json::Value {
        serde_json::from_slice(&self.run(args).stdout).unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

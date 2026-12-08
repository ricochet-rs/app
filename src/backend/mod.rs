//! A computer ricochet can run on: this one, or a Linux server reached over SSH.

mod local;
mod ssh;

pub use local::LocalBackend;
pub use ssh::{SshBackend, is_valid_host};

use crate::config::{Proxy, ProxySettings, ServerConfig};
use crate::controller::ServerStatus;
use crate::error::{AppError, Result};
use crate::paths::Paths;
use crate::release::Release;
use crate::service::Service;
use crate::shell::Shell;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Data in ricochet's home folder that can be deleted while ricochet stays installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Data {
    Cache,
    Database,
    Content,
}

impl Data {
    pub const ALL: [Self; 3] = [Self::Cache, Self::Database, Self::Content];

    pub fn title(self) -> &'static str {
        match self {
            Self::Cache => "Package cache",
            Self::Database => "Database",
            Self::Content => "Content",
        }
    }

    /// The files and folders under ricochet's `home` that hold this data.
    pub fn paths(self, home: &Path) -> Vec<PathBuf> {
        match self {
            Self::Cache => vec![home.join(".cache")],
            Self::Database => [
                "ricochet.sqlite3",
                "ricochet.sqlite3-shm",
                "ricochet.sqlite3-wal",
            ]
            .iter()
            .map(|name| home.join(name))
            .collect(),
            Self::Content => vec![home.join("content")],
        }
    }
}

/// One file or folder in a listing.
#[derive(Clone, Debug, PartialEq)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    /// Seconds since the Unix epoch.
    pub modified: Option<i64>,
}

/// Folders first, then by name.
pub fn sort_entries(entries: &mut [DirEntry]) {
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

/// The program listening on a port of a computer, such as one ricochet needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listener {
    pub port: u16,
    pub pid: u32,
    pub name: String,
}

/// The listener on `port` in the output of `ss -ltnpH`, such as `users:(("node",pid=812,fd=21))`.
fn listener_in_ss(output: &str, port: u16) -> Option<Listener> {
    let users = output
        .lines()
        .find_map(|line| line.split_once("users:((\""))?
        .1;
    let (name, rest) = users.split_once('"')?;
    let pid = rest.split_once("pid=")?.1;
    let pid = pid
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()?;
    Some(Listener {
        port,
        pid,
        name: name.to_owned(),
    })
}

/// The listener on `port` in the output of `lsof -F pc`, whose lines start with `p` for its id and `c` for its name.
fn listener_in_lsof(output: &str, port: u16) -> Option<Listener> {
    let pid = output.lines().find_map(|line| line.strip_prefix('p'))?;
    let name = output.lines().find_map(|line| line.strip_prefix('c'))?;
    Some(Listener {
        port,
        pid: pid.trim().parse().ok()?,
        name: name.trim().to_owned(),
    })
}

/// The id of the process listening on `port` in the output of `netstat -ano -p TCP`.
fn pid_in_netstat(output: &str, port: u16) -> Option<u32> {
    let suffix = format!(":{port}");
    output.lines().find_map(|line| {
        let columns: Vec<&str> = line.split_whitespace().collect();
        // A listener's remote address is all zeros, which holds in every language Windows speaks.
        match columns.as_slice() {
            ["TCP", local, remote, _, pid]
                if local.ends_with(&suffix) && remote.ends_with(":0") =>
            {
                pid.parse().ok()
            }
            _ => None,
        }
    })
}

/// The image name in the output of `tasklist /FO CSV /NH`, such as `"node.exe","812",...`.
fn name_in_tasklist(output: &str) -> Option<String> {
    let name = output.trim().strip_prefix('"')?.split_once('"')?.0;
    Some(name.to_owned())
}

pub trait Backend: Send + Sync {
    /// Paths on that computer.
    fn paths(&self) -> &Paths;
    fn shell(&self) -> &dyn Shell;
    fn service(&self) -> &dyn Service;
    /// Whether ricochet's `/health` answers on that computer within two seconds.
    fn health(&self, port: u16) -> bool;
    /// Whether ricochet could bind `port` on that computer.
    fn is_port_free(&self, port: u16) -> bool;
    /// The program listening on `port` on that computer, or `None` when nothing does or it can't tell.
    fn port_holder(&self, port: u16) -> Option<Listener>;
    /// Asks the program `pid` on that computer to quit, as `kill -15` does.
    fn stop_process(&self, pid: u32) -> Result<()>;
    fn install_release(&self, release: &Release) -> Result<()>;
    /// The package file `download_release` fetches for `release`, or `None` where the install downloads it itself.
    fn package_name(&self, _release: &Release) -> Option<String> {
        None
    }
    /// Fetches `release` onto that computer without installing it, so you can confirm the install first.
    fn download_release(&self, _release: &Release) -> Result<()> {
        Ok(())
    }
    /// Creates ricochet's folder and puts the files this app ships in it.
    fn prepare(&self) -> Result<()>;
    /// Removes ricochet, its data and its encryption keys: to the Trash where there is one, for good on a Linux server.
    fn uninstall(&self) -> Result<()>;
    /// The files and folders directly inside `path` on that computer.
    fn list_dir(&self, path: &Path) -> Result<Vec<DirEntry>>;
    /// Removes `paths` on that computer, skipping any that don't exist.
    fn remove_data(&self, paths: &[PathBuf]) -> Result<()>;
    /// The proxy that computer's own settings name, for the Network proxy pane's system choice.
    fn system_proxy(&self) -> Option<Proxy>;
    /// Sends that computer's downloads of ricochet through the proxy in `environment`.
    fn use_proxy(&self, environment: &[(String, String)]);

    /// The proxy variables ricochet's service gets on that computer, as `settings` choose them.
    fn proxy_environment(&self, settings: &ProxySettings) -> Vec<(String, String)> {
        settings
            .resolve(|| self.system_proxy())
            .map(|proxy| proxy.environment())
            .unwrap_or_default()
    }

    /// The last `lines` lines of the text file at `path` on that computer.
    fn tail(&self, path: &Path, lines: usize) -> Result<String> {
        let count = lines.to_string();
        let result = self
            .shell()
            .run("tail", &["-n", &count, &path.to_string_lossy()])?;
        if result.success {
            Ok(result.stdout)
        } else {
            Err(AppError::UserCommand(result.output()))
        }
    }
    /// Opens ricochet in a browser on this computer.
    fn open_dashboard(&self, port: u16) -> Result<()>;
    /// Makes ricochet answer on `localhost:port` of this computer, so the app can call its API.
    fn reach_dashboard(&self, _port: u16) -> Result<()> {
        Ok(())
    }
    /// Closes what `reach_dashboard` opened, once you no longer reach ricochet through it.
    fn close_dashboard(&self) {}

    /// The answers saved on that computer, or `None` before the first setup.
    fn load_config(&self) -> Option<ServerConfig> {
        let text = self.shell().read_text(&self.paths().config).ok()??;
        ServerConfig::parse(&text)
    }

    /// Whether the config exists but you can't read it yet, which an SSH host's config from before root gave it to you is.
    fn config_locked(&self) -> bool {
        false
    }

    /// Whether ricochet's config file exists on that computer, or `None` when the app couldn't check.
    fn has_config(&self) -> Option<bool> {
        self.shell()
            .read(&self.paths().config)
            .ok()
            .map(|text| text.is_some())
    }

    /// Whether commands that need root wait for a sudo password you haven't entered yet.
    fn awaiting_sudo(&self) -> bool {
        false
    }

    /// Lets commands that need root run with `password`, or fails when sudo refuses it.
    fn enter_sudo_password(&self, _password: String) -> Result<()> {
        Ok(())
    }

    fn installed(&self) -> Option<Release> {
        let binary = self.paths().binary.clone();
        let result = self
            .shell()
            .run_unprivileged(&binary.to_string_lossy(), &["--version"])
            .ok()?;
        result
            .success
            .then(|| Release::from_version_output(&result.stdout))
            .flatten()
    }

    fn save_config(&self, config: &ServerConfig, proxy_port: u16) -> Result<()> {
        let paths = self.paths();
        let existing = self.shell().read_text(&paths.config)?.unwrap_or_default();
        let text = config.render(&existing, proxy_port, &paths.home, &|port| {
            self.is_port_free(port)
        })?;
        self.shell().write(&paths.config, text.as_bytes(), true)?;
        Ok(())
    }

    /// Moves each internal port another app took since ricochet last ran, which only this computer does.
    fn move_taken_ports(&self) -> Result<()> {
        Ok(())
    }

    /// Starts ricochet, first moving taken ports while it is stopped, because it holds its own ports while it runs.
    fn start_server(&self) -> Result<()> {
        if !self.service().is_loaded() {
            self.move_taken_ports()?;
        }
        self.service().start()
    }

    /// Stops ricochet and starts it again through `start_server`, so a port another app took moves too.
    fn restart_server(&self) -> Result<()> {
        self.service().stop()?;
        self.start_server()
    }

    /// Runs `ricochet-server user --config <file> ...` and returns what it prints.
    fn users(&self, arguments: &[&str]) -> Result<String> {
        let paths = self.paths();
        let binary = paths.binary.to_string_lossy().into_owned();
        let config = paths.config.to_string_lossy().into_owned();
        let mut full = vec!["user", "--config", config.as_str()];
        full.extend_from_slice(arguments);
        let result = self.shell().run(&binary, &full)?;
        if !result.success {
            return Err(AppError::UserCommand(result.output()));
        }
        Ok(result.stdout.trim().to_owned())
    }

    fn status(&self, installed: bool, port: u16) -> ServerStatus {
        if !installed {
            ServerStatus::NotInstalled
        } else if self.health(port) {
            ServerStatus::Running
        } else if self.service().is_loaded() {
            ServerStatus::Starting
        } else {
            ServerStatus::Stopped
        }
    }

    fn wait_until_running(&self, port: u16) -> Result<()> {
        for _ in 0..60 {
            if self.health(port) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        let log = self
            .shell()
            .read_text(&self.paths().stderr)
            .ok()
            .flatten()
            .unwrap_or_default();
        let lines: Vec<&str> = log.lines().collect();
        Err(AppError::DidNotStart(
            lines[lines.len().saturating_sub(8)..].join("\n"),
        ))
    }

    fn install_latest(&self, progress: &dyn Fn(String)) -> Result<()> {
        let release = Release::latest()?;
        progress(format!("Downloading ricochet {}", release.version));
        self.install_release(&release)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node() -> Option<Listener> {
        Some(Listener {
            port: 6188,
            pid: 812,
            name: "node".into(),
        })
    }

    #[test]
    fn finds_the_listener_in_ss() {
        let output =
            "LISTEN 0      511          *:6188       *:*    users:((\"node\",pid=812,fd=21))\n";
        assert_eq!(listener_in_ss(output, 6188), node());
        assert_eq!(listener_in_ss("", 6188), None);
    }

    #[test]
    fn finds_the_listener_in_lsof() {
        assert_eq!(listener_in_lsof("p812\ncnode\n", 6188), node());
        assert_eq!(listener_in_lsof("", 6188), None);
    }

    #[test]
    fn finds_the_listener_in_netstat_and_tasklist() {
        let netstat = "\
  Proto  Local Address          Foreign Address        State           PID
  TCP    127.0.0.1:61880        127.0.0.1:6188         ESTABLISHED     40
  TCP    0.0.0.0:6188           0.0.0.0:0              LISTENING       812
";
        assert_eq!(pid_in_netstat(netstat, 6188), Some(812));
        assert_eq!(pid_in_netstat(netstat, 7000), None);
        assert_eq!(
            name_in_tasklist("\"node.exe\",\"812\",\"Console\",\"1\",\"52,412 K\"\r\n").as_deref(),
            Some("node.exe")
        );
    }
}

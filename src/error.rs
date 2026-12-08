use crate::backend::Listener;
use std::path::PathBuf;

/// Everything that can stop ricochet from being set up or started, worded for the person using the app.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    UserCommand(String),
    #[error(
        "Line {line} of ricochet-config.toml is invalid: {reason}. Fix the file and save again."
    )]
    InvalidConfig { line: usize, reason: String },
    #[error("ricochet can't start in its sandbox because {0} is missing.")]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    SandboxUnavailable(PathBuf),
    #[error("{}", port_in_use(*port, holder.as_ref()))]
    PortInUse { port: u16, holder: Option<Listener> },
    #[error("Couldn't download {0}. Check your internet connection and try again.")]
    Download(String),
    #[error("Couldn't start ricochet in the background. {0}")]
    Service(String),
    #[error("{0}")]
    Connection(String),
    #[error("{}", sudo_password(host, *wrong))]
    SudoPassword { host: String, wrong: bool },
    #[error("{}", did_not_start(.0))]
    DidNotStart(String),
    #[error("{0}")]
    Update(String),
    #[error("ricochet has no server build for this machine yet.")]
    UnsupportedPlatform,
    #[error("{0}")]
    Io(std::io::Error),
}

fn port_in_use(port: u16, holder: Option<&Listener>) -> String {
    match holder {
        Some(holder) => format!("Port {port} is in use by `{}`.", holder.name),
        None => format!("Port {port} is in use."),
    }
}

fn did_not_start(log: &str) -> String {
    if log.is_empty() {
        "ricochet didn't respond within a minute. Check Server > Logging > Live for details.".into()
    } else {
        format!("Ricochet stopped before it was ready:\n{log}")
    }
}

fn sudo_password(host: &str, wrong: bool) -> String {
    if wrong {
        format!("sudo on {host} didn't accept that password. Try again.")
    } else {
        format!(
            "ricochet runs as a system service on {host}, so the app needs your sudo password there."
        )
    }
}

pub type Result<T> = std::result::Result<T, AppError>;

/// Why a command that needs root didn't run: `sudo` on `host` asks for a password the app doesn't have yet.
#[derive(Debug, thiserror::Error)]
#[error("sudo on {host} needs your password.")]
pub struct SudoNeeded {
    pub host: String,
}

impl From<std::io::Error> for AppError {
    fn from(error: std::io::Error) -> Self {
        match error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<SudoNeeded>())
        {
            Some(needed) => Self::SudoPassword {
                host: needed.host.clone(),
                wrong: false,
            },
            None => Self::Io(error),
        }
    }
}

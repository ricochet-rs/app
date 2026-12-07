use super::{Backend, DirEntry, Listener, sort_entries};
use crate::command::CommandResult;
use crate::config::ServerConfig;
use crate::error::{AppError, Result, SudoNeeded};
use crate::paths::Paths;
use crate::release::Release;
use crate::service::{self, Service};
use crate::shell::Shell;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Quotes `value` as one word for a POSIX shell.
pub fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Whether `host` is safe to hand to `ssh`: an alias or `user@host`, never an option.
pub fn is_valid_host(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('-')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-_@:[]%".contains(c))
}

/// One line of `find -printf '%y\t%s\t%T@\t%f\n'`: type, size, modified time and name.
fn parse_find_line(line: &str) -> Option<DirEntry> {
    let mut fields = line.splitn(4, '\t');
    let kind = fields.next()?;
    let size = fields.next()?.parse().unwrap_or(0);
    let modified = fields
        .next()?
        .split('.')
        .next()
        .and_then(|seconds| seconds.parse().ok());
    let name = fields.next()?.to_owned();
    Some(DirEntry {
        name,
        is_dir: kind == "d",
        size,
        modified,
    })
}

/// `text` with every character an extended regular expression treats specially escaped.
fn regex_escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if r"\.^$|?*+()[]{}".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// What went wrong reaching `host`, from the text `ssh` printed, in words for the person using the app.
pub fn explain_ssh_error(host: &str, stderr: &str) -> String {
    let text = stderr.to_lowercase();
    if text.contains("could not resolve hostname") {
        format!("Can't find {host}. Check the name or add it to your SSH config.")
    } else if text.contains("permission denied") {
        format!(
            "{host} refused the login. Make sure `ssh {host}` signs in with a key and no password."
        )
    } else if text.contains("host key verification failed") {
        format!(
            "This machine doesn't trust {host} yet. Run `ssh {host}` once in a terminal to accept its host key."
        )
    } else if text.contains("connection refused")
        || text.contains("timed out")
        || text.contains("no route to host")
    {
        format!("Can't reach {host}. Check that it's online and running SSH.")
    } else {
        format!("Couldn't connect to {host}. {}", stderr.trim())
    }
}

/// How commands on the server get root, which the packaged ricochet needs for its unit, config and data.
#[derive(Clone, Default)]
enum Elevation {
    /// Not yet known, while connecting.
    #[default]
    None,
    /// You log in as root.
    Root,
    /// `sudo` needs no password.
    Passwordless,
    /// `sudo` reads this password from stdin.
    Password(String),
    /// `sudo` asks for a password you haven't entered yet, so only read-only checks run.
    AwaitingPassword,
}

/// A computer reached through the system `ssh`, so your SSH config, agent and keys apply.
pub struct SshShell {
    host: String,
    control_dir: PathBuf,
    elevation: Mutex<Elevation>,
}

impl SshShell {
    pub fn new(host: &str) -> Result<Self> {
        if !is_valid_host(host) {
            return Err(AppError::Connection(format!(
                "`{host}` isn't an SSH host. Use an SSH config alias or user@host."
            )));
        }
        let control_dir = dirs::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("ricochet-app");
        let _ = std::fs::create_dir_all(&control_dir);
        Ok(Self {
            host: host.to_owned(),
            control_dir,
            elevation: Mutex::new(Elevation::None),
        })
    }

    fn options(&self) -> Vec<String> {
        let mut options: Vec<String> = vec![
            "-o".into(),
            "BatchMode=yes".into(),
            "-o".into(),
            "ConnectTimeout=10".into(),
        ];
        // Windows' OpenSSH has no connection sharing, so every command there opens its own connection.
        if cfg!(not(windows)) {
            options.extend([
                "-o".into(),
                "ControlMaster=auto".into(),
                "-o".into(),
                "ControlPersist=120".into(),
                "-o".into(),
                format!("ControlPath={}/ssh-%C", self.control_dir.display()),
            ]);
        }
        options
    }

    /// Runs `script` as root in the remote shell, feeding it `input`.
    fn script(&self, script: &str, input: Option<&[u8]>) -> io::Result<CommandResult> {
        let elevation = self
            .elevation
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match elevation {
            Elevation::AwaitingPassword => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                SudoNeeded {
                    host: self.host.clone(),
                },
            )),
            Elevation::None | Elevation::Root => self.unelevated(script, input),
            Elevation::Passwordless => {
                self.unelevated(&format!("sudo -n sh -c {}", sh_quote(script)), input)
            }
            Elevation::Password(password) => {
                // `-k` makes sudo always read the password, which it does one byte at a time,
                // so the rest of stdin still reaches the script.
                let mut stdin = format!("{password}\n").into_bytes();
                stdin.extend_from_slice(input.unwrap_or_default());
                self.unelevated(
                    &format!("sudo -k -S -p '' sh -c {}", sh_quote(script)),
                    Some(&stdin),
                )
            }
        }
    }

    /// Runs `script` as the user you log in as, feeding it `input`.
    fn unelevated(&self, script: &str, input: Option<&[u8]>) -> io::Result<CommandResult> {
        let mut child = crate::command::new("ssh")
            .args(self.options())
            .arg(&self.host)
            .arg(script)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
            stdin.write_all(input)?;
        }
        let output = child.wait_with_output()?;
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        // ssh itself exits 255 when it could not connect or authenticate.
        if output.status.code() == Some(255) {
            return Err(io::Error::other(stderr.trim().to_owned()));
        }
        Ok(CommandResult {
            success: output.status.success(),
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr,
        })
    }

    fn sh(&self, script: &str) -> io::Result<CommandResult> {
        self.script(script, None)
    }

    /// Runs a read-only `script` as your login, and as root only when your login can't read what it needs.
    fn read_only(&self, script: &str) -> io::Result<CommandResult> {
        let result = self.unelevated(script, None)?;
        if result.success {
            return Ok(result);
        }
        self.sh(script)
    }
}

/// `program` and `arguments` as one shell command that replaces the shell.
fn exec_line(program: &str, arguments: &[&str]) -> String {
    let words: Vec<String> = std::iter::once(program)
        .chain(arguments.iter().copied())
        .map(sh_quote)
        .collect();
    format!("exec {}", words.join(" "))
}

impl Shell for SshShell {
    fn run(&self, program: &str, arguments: &[&str]) -> io::Result<CommandResult> {
        self.sh(&exec_line(program, arguments))
    }

    fn run_unprivileged(&self, program: &str, arguments: &[&str]) -> io::Result<CommandResult> {
        self.unelevated(&exec_line(program, arguments), None)
    }

    fn read(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
        let path = sh_quote(&path.to_string_lossy());
        let result = self.sh(&format!(
            "if [ -f {path} ]; then cat {path}; else exit 3; fi"
        ))?;
        match result.code {
            Some(0) => Ok(Some(result.stdout.into_bytes())),
            Some(3) => Ok(None),
            _ => Err(io::Error::other(result.output())),
        }
    }

    fn write(&self, path: &Path, contents: &[u8], private: bool) -> io::Result<()> {
        let path = sh_quote(&path.to_string_lossy());
        let mode = if private { "600" } else { "644" };
        let result = self.script(
            &format!(
                "set -e; mkdir -p \"$(dirname {path})\"; umask 077; cat > {path}.tmp; chmod {mode} {path}.tmp; mv -f {path}.tmp {path}"
            ),
            Some(contents),
        )?;
        if result.success {
            Ok(())
        } else {
            Err(io::Error::other(result.output()))
        }
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        self.sh(&format!("rm -f {}", sh_quote(&path.to_string_lossy())))
            .map(|_| ())
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        self.sh(&format!("mkdir -p {}", sh_quote(&path.to_string_lossy())))
            .map(|_| ())
    }
}

/// The ricochet package a Linux server installs: a `.deb` for `apt`, an `.rpm` for `dnf`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Package {
    Deb { arch: String },
    Rpm { arch: String },
}

impl Package {
    /// The file name ricochet publishes for `release`, as the installation guide names it.
    pub fn file_name(&self, release: &Release) -> String {
        let version = &release.version;
        match self {
            Self::Deb { arch } => format!("ricochet-server_{version}-1_{arch}.deb"),
            Self::Rpm { arch } => format!("ricochet-server-{version}-1.el10.{arch}.rpm"),
        }
    }

    /// The command that installs the downloaded `file`, which also handles upgrades and downgrades.
    fn install_command(&self, file: &str) -> String {
        match self {
            Self::Deb { .. } => format!(
                "DEBIAN_FRONTEND=noninteractive apt-get install -y --allow-downgrades {file}"
            ),
            Self::Rpm { .. } => format!("dnf install -y {file}"),
        }
    }

    fn remove_command(&self) -> &'static str {
        match self {
            Self::Deb { .. } => "DEBIAN_FRONTEND=noninteractive apt-get purge -y ricochet-server",
            Self::Rpm { .. } => "dnf remove -y ricochet-server",
        }
    }
}

/// Where a downloaded package waits until you confirm the install.
const DOWNLOADS: &str = "/var/cache/ricochet-app";

/// A Linux computer reached over SSH, where ricochet runs from its `.deb` or `.rpm` package.
pub struct SshBackend {
    host: String,
    /// The user you log in as, who owns ricochet's config so reading and saving it needs no root.
    login: String,
    paths: Arc<Paths>,
    shell: Arc<SshShell>,
    service: Box<dyn Service>,
    package: Package,
    tunnel: Mutex<Option<(u16, Child)>>,
    /// The proxy variables for downloads on that computer, from its Network proxy pane.
    proxy: Mutex<Vec<(String, String)>>,
}

impl SshBackend {
    /// Connects to `host` and checks it can run the ricochet package, which needs `apt` or `dnf`, systemd, curl and root.
    pub fn connect(host: &str) -> Result<Self> {
        let shell = Arc::new(SshShell::new(host)?);
        let connection_error =
            |error: io::Error| AppError::Connection(explain_ssh_error(host, &error.to_string()));
        let system = shell.run("uname", &["-sm"]).map_err(connection_error)?;
        let mut words = system.stdout.split_whitespace();
        if words.next() != Some("Linux") {
            return Err(AppError::Connection(format!(
                "{host} isn't running Linux. Ricochet can only manage Linux computers over SSH."
            )));
        }
        let machine = words.next().unwrap_or_default().to_owned();
        let needs = shell.sh("command -v curl >/dev/null && command -v systemctl >/dev/null")?;
        if !needs.success {
            return Err(AppError::Service(format!(
                "{host} needs curl and systemd to run ricochet."
            )));
        }
        let package = if shell.sh("command -v apt-get >/dev/null")?.success {
            let arch = shell.run("dpkg", &["--print-architecture"])?.stdout;
            Package::Deb {
                arch: arch.trim().to_owned(),
            }
        } else if shell.sh("command -v dnf >/dev/null")?.success {
            Package::Rpm { arch: machine }
        } else {
            return Err(AppError::Connection(format!(
                "{host} has neither apt nor dnf. ricochet's packages are for Debian, Ubuntu, RHEL and AlmaLinux."
            )));
        };
        *shell.elevation.lock().unwrap_or_else(|e| e.into_inner()) = Self::elevation(&shell)?;
        let login = shell.unelevated("id -un", None)?.stdout.trim().to_owned();
        let paths = Arc::new(Paths::packaged());
        let service = service::packaged_unit(shell.clone());
        Ok(Self {
            host: host.to_owned(),
            login,
            paths,
            shell,
            service,
            package,
            tunnel: Mutex::new(None),
            proxy: Mutex::new(Vec::new()),
        })
    }

    /// How this login gets root: as root itself, through passwordless sudo, or through sudo with a password,
    /// which the app asks for only once something needs root.
    fn elevation(shell: &SshShell) -> Result<Elevation> {
        if shell.sh("[ \"$(id -u)\" = 0 ]")?.success {
            return Ok(Elevation::Root);
        }
        if shell.sh("sudo -n true")?.success {
            return Ok(Elevation::Passwordless);
        }
        Ok(Elevation::AwaitingPassword)
    }

    fn check_password(shell: &SshShell, host: &str, password: String) -> Result<Elevation> {
        if password.is_empty() {
            return Err(AppError::SudoPassword {
                host: host.to_owned(),
                wrong: true,
            });
        }
        let check = shell.unelevated(
            "sudo -k -S -p '' true",
            Some(format!("{password}\n").as_bytes()),
        )?;
        if check.success {
            Ok(Elevation::Password(password))
        } else {
            Err(AppError::SudoPassword {
                host: host.to_owned(),
                wrong: true,
            })
        }
    }

    fn download_path(&self, release: &Release) -> String {
        format!("{DOWNLOADS}/{}", self.package.file_name(release))
    }

    /// Whether the package for `release` waits in the downloads folder.
    fn downloaded(&self, release: &Release) -> bool {
        let path = sh_quote(&self.download_path(release));
        self.shell
            .sh(&format!("[ -s {path} ]"))
            .is_ok_and(|result| result.success)
    }

    /// Makes ricochet's config belong to your login with mode 600, which the root service still reads.
    fn give_config_to_login(&self) -> Result<()> {
        let path = sh_quote(&self.paths.config.to_string_lossy());
        let login = sh_quote(&self.login);
        let result = self
            .shell
            .sh(&format!("chown {login}: {path} && chmod 600 {path}"))?;
        if result.success {
            Ok(())
        } else {
            Err(AppError::UserCommand(result.output()))
        }
    }

    /// Keeps `ssh -L port:localhost:port` open so the dashboard answers on this computer.
    fn ensure_tunnel(&self, port: u16) -> Result<()> {
        let mut tunnel = self.tunnel.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((open_port, child)) = tunnel.as_mut() {
            if *open_port == port && matches!(child.try_wait(), Ok(None)) {
                return Ok(());
            }
            let _ = child.kill();
        }
        *tunnel = None;
        let forward = format!("{port}:localhost:{port}");
        // A shared master would take over the forward and let this ssh exit, so release any it holds.
        let _ = crate::command::new("ssh")
            .args(self.shell.options())
            .args(["-O", "cancel", "-L", &forward])
            .arg(&self.host)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let leftover = format!(
            "ssh -o ControlMaster=no -o ControlPath=none .* -L {} {} cat",
            regex_escape(&forward),
            regex_escape(&self.host)
        );
        let _ = crate::command::new("pkill")
            .args(["-f", &leftover])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let local = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let port_taken = || {
            AppError::Connection(format!(
                "Another app is using port {port}. Stop it, or stop ricochet on this machine, and try again."
            ))
        };
        if std::net::TcpStream::connect_timeout(&local, Duration::from_millis(200)).is_ok() {
            return Err(port_taken());
        }
        // ssh keeps the first value it reads for an option, so these override the shared master in `options`.
        let mut child = crate::command::new("ssh")
            .args(["-o", "ControlMaster=no", "-o", "ControlPath=none"])
            .args(self.shell.options())
            .args(["-T", "-o", "ExitOnForwardFailure=yes", "-L", &forward])
            .arg(&self.host)
            // The remote `cat` ends when this app's end of stdin closes, so the tunnel never outlives the app.
            .arg("cat > /dev/null")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if !matches!(child.try_wait(), Ok(None)) {
                break;
            }
            if std::net::TcpStream::connect_timeout(&local, Duration::from_millis(200)).is_ok() {
                *tunnel = Some((port, child));
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if matches!(child.try_wait(), Ok(None)) {
            let _ = child.kill();
            let _ = child.wait();
        }
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            let _ = io::Read::read_to_string(&mut pipe, &mut stderr);
        }
        if stderr.contains("Address already in use") || stderr.contains("cannot listen to port") {
            return Err(port_taken());
        }
        Err(AppError::Connection(explain_ssh_error(&self.host, &stderr)))
    }
}

impl Drop for SshBackend {
    fn drop(&mut self) {
        if let Some((_, child)) = self
            .tunnel
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            let _ = child.kill();
        }
    }
}

impl Backend for SshBackend {
    fn paths(&self) -> &Paths {
        &self.paths
    }

    fn shell(&self) -> &dyn Shell {
        self.shell.as_ref()
    }

    fn service(&self) -> &dyn Service {
        self.service.as_ref()
    }

    fn health(&self, port: u16) -> bool {
        let url = format!("http://localhost:{port}/health");
        self.shell
            .run_unprivileged(
                "curl",
                &["-fsS", "--noproxy", "*", "-o", "/dev/null", "-m", "2", &url],
            )
            .is_ok_and(|result| result.success)
    }

    fn is_port_free(&self, port: u16) -> bool {
        let script =
            format!("ss -ltnH 'sport = :{port}' 2>/dev/null | grep -q . && exit 1; exit 0");
        self.shell
            .unelevated(&script, None)
            .is_ok_and(|result| result.success)
    }

    /// Checks without root, because only root can read the packaged config.
    fn has_config(&self) -> Option<bool> {
        let config = sh_quote(&self.paths.config.to_string_lossy());
        let result = self
            .shell
            .unelevated(
                &format!("if [ -f {config} ]; then exit 0; else exit 3; fi"),
                None,
            )
            .ok()?;
        match result.code {
            Some(0) => Some(true),
            Some(3) => Some(false),
            _ => None,
        }
    }

    /// Reads the config as your login, which owns it. A config root still owns, from before, needs the sudo
    /// password once, and then becomes yours.
    fn load_config(&self) -> Option<ServerConfig> {
        let config = sh_quote(&self.paths.config.to_string_lossy());
        let mine = self
            .shell
            .unelevated(
                &format!("if [ ! -e {config} ]; then exit 3; fi; cat {config}"),
                None,
            )
            .ok()?;
        match mine.code {
            Some(0) => return ServerConfig::parse(&mine.stdout),
            Some(3) => return None,
            _ => {}
        }
        if self.awaiting_sudo() {
            return None;
        }
        let text = self.shell.read_text(&self.paths.config).ok()??;
        let _ = self.give_config_to_login();
        ServerConfig::parse(&text)
    }

    fn config_locked(&self) -> bool {
        let config = sh_quote(&self.paths.config.to_string_lossy());
        self.shell
            .unelevated(&format!("[ -e {config} ] && [ ! -r {config} ]"), None)
            .is_ok_and(|result| result.success)
    }

    /// Writes the config as your login, and as root only to create it or to take it back from root.
    fn save_config(&self, config: &ServerConfig, proxy_port: u16) -> Result<()> {
        let path = sh_quote(&self.paths.config.to_string_lossy());
        let existing = match self.shell.unelevated(
            &format!("if [ ! -e {path} ]; then exit 3; fi; cat {path}"),
            None,
        )? {
            result if result.code == Some(0) => result.stdout,
            result if result.code == Some(3) => String::new(),
            _ => self
                .shell
                .read_text(&self.paths.config)?
                .unwrap_or_default(),
        };
        let text = config.render(&existing, proxy_port, &self.paths.home, &|port| {
            self.is_port_free(port)
        })?;
        let mine = self.shell.unelevated(
            &format!("[ -O {path} ] || exit 3; umask 077; cat > {path}"),
            Some(text.as_bytes()),
        )?;
        match mine.code {
            Some(0) => Ok(()),
            Some(3) => {
                self.shell
                    .write(&self.paths.config, text.as_bytes(), true)?;
                self.give_config_to_login()
            }
            _ => Err(AppError::UserCommand(mine.output())),
        }
    }

    fn close_dashboard(&self) {
        if let Some((_, mut child)) = self.tunnel.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn tail(&self, path: &Path, lines: usize) -> Result<String> {
        let path = sh_quote(&path.to_string_lossy());
        let result = self.shell.read_only(&format!("tail -n {lines} {path}"))?;
        if result.success {
            Ok(result.stdout)
        } else {
            Err(AppError::UserCommand(result.output()))
        }
    }

    fn awaiting_sudo(&self) -> bool {
        matches!(
            *self
                .shell
                .elevation
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
            Elevation::AwaitingPassword
        )
    }

    fn enter_sudo_password(&self, password: String) -> Result<()> {
        let elevation = Self::check_password(&self.shell, &self.host, password)?;
        *self
            .shell
            .elevation
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = elevation;
        Ok(())
    }

    fn port_holder(&self, port: u16) -> Option<Listener> {
        let result = self
            .shell
            .sh(&format!("ss -ltnpH 'sport = :{port}' 2>/dev/null"))
            .ok()?;
        super::listener_in_ss(&result.stdout, port)
    }

    fn stop_process(&self, pid: u32) -> Result<()> {
        let result = self.shell.sh(&format!("kill -15 {pid}"))?;
        if result.success {
            Ok(())
        } else {
            Err(AppError::UserCommand(format!(
                "Couldn't stop process {pid} on {}. {}",
                self.host,
                result.output()
            )))
        }
    }

    fn package_name(&self, release: &Release) -> Option<String> {
        Some(self.package.file_name(release))
    }

    fn download_release(&self, release: &Release) -> Result<()> {
        let file = self.package.file_name(release);
        let url = sh_quote(&release.package_url(&file));
        let path = sh_quote(&self.download_path(release));
        // The proxy can hold a password, so it reaches curl through stdin rather than a command line `ps` shows.
        let proxy: String = self
            .proxy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(name, value)| format!("{name}={}\n", sh_quote(value)))
            .collect();
        let script = format!(
            "set -e; set -a; . /dev/stdin; set +a; mkdir -p {DOWNLOADS}; rm -f {DOWNLOADS}/ricochet-server*; curl -fsSL {url} -o {path}.part; mv -f {path}.part {path}"
        );
        let result = self.shell.script(&script, Some(proxy.as_bytes()))?;
        if result.success {
            Ok(())
        } else {
            Err(AppError::UserCommand(format!(
                "{} couldn't download {file}. {}",
                self.host,
                result.output()
            )))
        }
    }

    /// Installs the package `download_release` fetched, fetching it first when it is missing.
    fn install_release(&self, release: &Release) -> Result<()> {
        if !self.downloaded(release) {
            self.download_release(release)?;
        }
        let path = sh_quote(&self.download_path(release));
        let script = format!(
            "set -e; {}; rm -f {path}",
            self.package.install_command(&path)
        );
        let result = self.shell.sh(&script)?;
        if result.success {
            Ok(())
        } else {
            Err(AppError::UserCommand(format!(
                "{} couldn't install {}. {}",
                self.host,
                self.package.file_name(release),
                result.output()
            )))
        }
    }

    /// The package creates ricochet's folders and ships renv, so this only makes sure its home exists,
    /// creating it as root only when it's missing.
    fn prepare(&self) -> Result<()> {
        let home = self.paths.home.to_string_lossy();
        let exists = self
            .shell
            .run_unprivileged("test", &["-d", &home])
            .is_ok_and(|result| result.success);
        if !exists {
            self.shell.create_dir_all(&self.paths.home)?;
        }
        Ok(())
    }

    /// Removes the package and deletes ricochet's folders and log, because a Linux server has no Trash to move them to.
    fn uninstall(&self) -> Result<()> {
        let result = self.shell.sh(self.package.remove_command())?;
        if !result.success {
            return Err(AppError::UserCommand(result.output()));
        }
        self.remove_data(&[
            PathBuf::from("/var/lib/ricochet"),
            self.paths.stderr.clone(),
            PathBuf::from(DOWNLOADS),
        ])
    }

    fn list_dir(&self, path: &Path) -> Result<Vec<DirEntry>> {
        let script = format!(
            "find {} -mindepth 1 -maxdepth 1 -printf '%y\\t%s\\t%T@\\t%f\\n'",
            sh_quote(&path.to_string_lossy())
        );
        let result = self.shell.read_only(&script)?;
        if !result.success {
            return Err(AppError::UserCommand(result.output()));
        }
        let mut entries: Vec<DirEntry> =
            result.stdout.lines().filter_map(parse_find_line).collect();
        sort_entries(&mut entries);
        Ok(entries)
    }

    /// The proxy that `HTTPS_PROXY` names in a login shell there, as `/etc/environment` or a profile sets it.
    fn system_proxy(&self) -> Option<crate::config::Proxy> {
        let printed = self.shell.unelevated("sh -lc env", None).ok()?.stdout;
        crate::config::Proxy::from_environment(
            printed.lines().filter_map(|line| line.split_once('=')),
        )
    }

    fn use_proxy(&self, environment: &[(String, String)]) {
        *self.proxy.lock().unwrap_or_else(|e| e.into_inner()) = environment.to_vec();
    }

    /// Deletes `paths` for good, because a Linux server has no Trash to move them to.
    fn remove_data(&self, paths: &[PathBuf]) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let quoted: Vec<String> = paths
            .iter()
            .map(|path| sh_quote(&path.to_string_lossy()))
            .collect();
        let result = self.shell.sh(&format!("rm -rf -- {}", quoted.join(" ")))?;
        if result.success {
            Ok(())
        } else {
            Err(AppError::UserCommand(result.output()))
        }
    }

    fn reach_dashboard(&self, port: u16) -> Result<()> {
        self.ensure_tunnel(port)
    }

    fn open_dashboard(&self, port: u16) -> Result<()> {
        self.ensure_tunnel(port)?;
        let _ = open::that(format!("http://localhost:{port}"));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_survives_single_quotes() {
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
        assert_eq!(sh_quote("a b"), "'a b'");
    }

    #[test]
    fn an_unreachable_host_fails_with_a_clear_message() {
        let error = SshBackend::connect("ricochet-test.invalid")
            .err()
            .expect("should not connect");
        assert!(
            error
                .to_string()
                .starts_with("Can't find ricochet-test.invalid."),
            "{error}"
        );
    }

    #[test]
    fn ssh_failures_are_explained_in_plain_words() {
        let say = |text| explain_ssh_error("devbox", text);
        assert!(say("Permission denied (publickey).").contains("refused the login"));
        assert!(say("Host key verification failed.").contains("host key"));
        assert!(
            say("ssh: connect to host devbox port 22: Connection refused").contains("Can't reach")
        );
        assert!(say("something odd").ends_with("something odd"));
    }

    #[test]
    fn hosts_cannot_be_options_or_commands() {
        assert!(is_valid_host("devbox"));
        assert!(is_valid_host("me@10.0.0.5"));
        assert!(is_valid_host("[fe80::1]"));
        assert!(!is_valid_host("-oProxyCommand=evil"));
        assert!(!is_valid_host("host; rm -rf /"));
        assert!(!is_valid_host(""));
    }

    #[test]
    fn find_lines_become_entries() {
        let entry = parse_find_line("d\t4096\t1762455300.1234567890\tcontent").unwrap();
        assert_eq!(entry.name, "content");
        assert!(entry.is_dir);
        assert_eq!(entry.modified, Some(1762455300));
        let file = parse_find_line("f\t323584\t1762457760.0\tricochet.sqlite3").unwrap();
        assert!(!file.is_dir);
        assert_eq!(file.size, 323584);
        assert!(parse_find_line("garbage").is_none());
    }

    #[test]
    fn regex_escape_keeps_hosts_literal() {
        assert_eq!(regex_escape("me@10.0.0.5"), r"me@10\.0\.0\.5");
        assert_eq!(regex_escape("[fe80::1]"), r"\[fe80::1\]");
    }

    #[test]
    fn package_names_follow_the_installation_guide() {
        let release = Release {
            version: "0.26.1".into(),
        };
        let deb = Package::Deb {
            arch: "amd64".into(),
        };
        let rpm = Package::Rpm {
            arch: "aarch64".into(),
        };
        assert_eq!(
            deb.file_name(&release),
            "ricochet-server_0.26.1-1_amd64.deb"
        );
        assert_eq!(
            rpm.file_name(&release),
            "ricochet-server-0.26.1-1.el10.aarch64.rpm"
        );
    }
}

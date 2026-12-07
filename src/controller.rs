//! Installs ricochet-server on a computer, starts and stops it, and reports whether it answers.

use crate::backend::{Backend, Listener, LocalBackend};
use crate::config::ServerConfig;
use crate::connections::{Connection, Store, discover_ssh_hosts};
use crate::error::{AppError, Result};
use crate::paths::Paths;
use crate::release::Release;
use futures::StreamExt;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui::{AsyncApp, Context, WeakEntity};
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_PORT: u16 = 6188;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerStatus {
    NotInstalled,
    Stopped,
    Starting,
    Running,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Failure {
    pub title: String,
    pub message: String,
    /// The port ricochet needs that something else holds, which the alert links to the setting of.
    pub port_in_use: Option<u16>,
    /// The program holding the port ricochet needs, which you can stop from the alert.
    pub port_holder: Option<Listener>,
}

/// What a finished operation changes in what the controller shows.
#[derive(Default)]
struct Update {
    configured: Option<bool>,
    proxy_port: Option<Option<u16>>,
    open_dashboard: bool,
    /// The computer now being managed, once connected.
    connection: Option<(Connection, Arc<dyn Backend>)>,
    /// The answers saved on that computer.
    saved: Option<Option<ServerConfig>>,
    /// The release whose package now waits on that computer for you to confirm the install.
    downloaded: Option<Release>,
    /// The release now installed on that computer, as its `--version` reports it.
    installed: Option<Release>,
    /// Whether the config exists but your login can't read it yet.
    config_locked: Option<bool>,
}

#[allow(clippy::large_enum_variant)]
enum Event {
    Activity(String),
    Done(Result<Update>),
}

/// Reports the step an operation is on while it runs on its own thread.
struct Progress(UnboundedSender<Event>);

impl Progress {
    fn activity(&self, activity: impl Into<String>) {
        let _ = self.0.unbounded_send(Event::Activity(activity.into()));
    }
}

/// An operation's work, which runs on its own thread and can run again.
type Work = dyn Fn(&Arc<dyn Backend>, &Progress) -> Result<Update> + Send + Sync;

/// Starts an operation again.
type Retry = Box<dyn FnOnce(&mut ServerController, &mut Context<ServerController>)>;

pub struct ServerController {
    backend: Arc<dyn Backend>,
    pub connection: Connection,
    store: Store,
    /// SSH hosts found in your SSH config.
    pub discovered: Vec<String>,
    pub status: ServerStatus,
    pub installed: Option<Release>,
    latest: Option<Release>,
    pub activity: Option<String>,
    pub failure: Option<Failure>,
    pub is_configured: bool,
    /// The port ricochet serves on as last saved, or `None` before the first setup.
    pub proxy_port: Option<u16>,
    /// The answers saved on the computer being managed, and a count that grows each time they are read again.
    pub saved: Option<ServerConfig>,
    pub generation: u64,
    /// Whether the last-used SSH computer is still being reached on launch.
    pub loading: bool,
    /// The SSH host being connected to, until the connection succeeds.
    connecting: Option<Connection>,
    /// The SSH host whose sudo password an operation waits for.
    pub needs_password: Option<Connection>,
    /// Whether the SSH host's config still belongs to root, so settings need the sudo password once to read it.
    pub config_locked: bool,
    /// The operation that stopped for the sudo password, which runs again once you enter it.
    retry: Option<Retry>,
    /// The release whose package waits on the SSH host for you to confirm the install.
    pub downloaded: Option<Release>,
    /// Whether `installed` and `status` still await their first full read on this computer.
    pub checking: bool,
    /// Whether quitting leaves ricochet on this computer running, as when the app quits to relaunch its update.
    pub keep_running_on_quit: bool,
}

impl ServerController {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let store = Store::load();
        let connection = store.active.clone().unwrap_or(Connection::Local);
        let backend: Arc<dyn Backend> = Arc::new(LocalBackend::new());
        let reconnect = connection.is_remote();
        let saved = if reconnect {
            None
        } else {
            backend.load_config()
        };
        let this = Self {
            backend,
            connection,
            store,
            discovered: discover_ssh_hosts(),
            status: ServerStatus::Stopped,
            installed: None,
            latest: None,
            activity: None,
            failure: None,
            is_configured: saved.is_some(),
            proxy_port: saved.as_ref().and_then(|config| config.server.proxy_port()),
            saved,
            generation: 0,
            loading: reconnect,
            connecting: None,
            needs_password: None,
            config_locked: false,
            retry: None,
            downloaded: None,
            checking: true,
            keep_running_on_quit: false,
        };
        cx.spawn(async move |this, cx| Self::watch(this, cx).await)
            .detach();
        cx.on_app_quit(|this, _| {
            if !this.keep_running_on_quit {
                Self::stop_local_server();
            }
            async {}
        })
        .detach();
        this
    }

    /// Stops ricochet on this computer, whichever computer the app shows.
    /// It runs before the quit handler returns, because GPUI waits only 200 ms for the handler's future.
    fn stop_local_server() {
        let local = LocalBackend::new();
        if local.service().is_loaded() {
            let _ = local.service().stop();
        }
    }

    pub fn backend(&self) -> Arc<dyn Backend> {
        self.backend.clone()
    }

    /// The computers you connected to: this one and the SSH hosts you added.
    pub fn connected(&self) -> Vec<Connection> {
        self.store.connected()
    }

    /// Forgets an SSH host you added; the one being managed stays until you switch away.
    pub fn forget(&mut self, host: &str, cx: &mut Context<Self>) {
        self.store.forget(host);
        self.store.save();
        cx.notify();
    }

    /// Every computer to offer: this one, hosts you saved, and hosts from your SSH config.
    pub fn choices(&self) -> Vec<Connection> {
        self.store.choices(&self.discovered)
    }

    /// Where you open ricochet, as seen from this computer: an SSH host's public address,
    /// or `localhost` here and through the tunnel.
    pub fn dashboard(&self) -> String {
        match self.public_url() {
            Some(url) => url,
            None => format!(
                "http://localhost:{}",
                self.proxy_port.unwrap_or(DEFAULT_PORT)
            ),
        }
    }

    /// The URL in the SSH host's settings, which the app opens ricochet at unless you turned on the SSH tunnel.
    pub fn public_url(&self) -> Option<String> {
        let server = &self.saved.as_ref()?.server;
        (self.connection.is_remote() && !server.tunnel)
            .then(|| server.public_url())
            .flatten()
    }

    /// Whether you turned on the SSH tunnel in the SSH host's settings.
    pub fn uses_tunnel(&self) -> bool {
        self.connection.is_remote()
            && self
                .saved
                .as_ref()
                .is_some_and(|config| config.server.tunnel)
    }

    /// Whether the app can show ricochet: always here, and on an SSH host once its settings have a URL or the tunnel.
    pub fn reachable(&self) -> bool {
        !self.connection.is_remote() || self.uses_tunnel() || self.public_url().is_some()
    }

    pub fn open_dashboard(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let port = self.proxy_port.unwrap_or(DEFAULT_PORT);
        if !self.reachable() {
            return;
        }
        let url = self.public_url();
        cx.spawn(async move |this, cx| {
            let opened = cx
                .background_executor()
                .spawn(async move {
                    match url {
                        Some(url) => open::that(url).map_err(crate::error::AppError::from),
                        None => backend.open_dashboard(port),
                    }
                })
                .await;
            if let Err(error) = opened {
                let _ = this.update(cx, |this, cx| {
                    this.failure = Some(Failure {
                        title: "Couldn't open ricochet".into(),
                        message: error.to_string(),
                        ..Failure::default()
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn available_update(&self) -> Option<Release> {
        let (latest, installed) = (self.latest.as_ref()?, self.installed.as_ref()?);
        latest.is_newer_than(installed).then(|| latest.clone())
    }

    pub fn dismiss_failure(&mut self, cx: &mut Context<Self>) {
        self.failure = None;
        cx.notify();
    }

    /// Asks the program holding the port ricochet needs to quit, and waits up to ten seconds for the port to free up.
    pub fn stop_port_holder(&mut self, listener: Listener, cx: &mut Context<Self>) {
        self.perform(
            &format!("Stopping {}", listener.name),
            "Couldn't stop the program",
            cx,
            move |backend, _| {
                backend.stop_process(listener.pid)?;
                for _ in 0..20 {
                    if backend.is_port_free(listener.port) {
                        return Ok(Update::default());
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
                Err(AppError::PortInUse {
                    port: listener.port,
                    holder: backend.port_holder(listener.port),
                })
            },
        );
    }

    /// Gives up on what waited for the sudo password.
    pub fn cancel_password(&mut self, cx: &mut Context<Self>) {
        self.needs_password = None;
        self.retry = None;
        cx.notify();
    }

    /// Whether commands that need root on the computer being managed wait for its sudo password.
    pub fn awaiting_sudo(&self) -> bool {
        self.backend.awaiting_sudo()
    }

    /// Lets commands run as root on the SSH host with `password`, reads its config, then runs what waited for it.
    pub fn enter_sudo_password(&mut self, password: String, cx: &mut Context<Self>) {
        self.perform(
            "Checking your sudo password",
            "Couldn't sign in to sudo",
            cx,
            move |backend, _| {
                backend.enter_sudo_password(password.clone())?;
                let saved = backend.load_config();
                if let Some(config) = &saved {
                    backend.use_proxy(&backend.proxy_environment(&config.proxy));
                }
                Ok(Update {
                    proxy_port: saved.as_ref().map(|config| config.server.proxy_port()),
                    saved: Some(saved),
                    config_locked: Some(backend.config_locked()),
                    ..Update::default()
                })
            },
        );
    }

    /// The newest ricochet release, once the app has checked.
    pub fn latest(&self) -> Option<&Release> {
        self.latest.as_ref()
    }

    /// Logs in to `connection` and shows what ricochet looks like there.
    /// A config that root still owns waits for the sudo password, so its port comes from the last time the app read it.
    pub fn switch(&mut self, connection: Connection, cx: &mut Context<Self>) {
        if self.activity.is_some() {
            return;
        }
        let activity = format!("Connecting to {}", connection.name());
        self.connecting = Some(connection.clone());
        let known_port = match &connection {
            Connection::Ssh { host } => self.store.ports.get(host).copied(),
            Connection::Local => None,
        };
        self.perform(&activity, "Couldn't connect", cx, move |_, _| {
            let backend = connection.connect()?;
            let saved = backend.load_config();
            if let Some(config) = &saved {
                backend.use_proxy(&backend.proxy_environment(&config.proxy));
            }
            let configured = saved.is_some() || backend.has_config() == Some(true);
            let locked = backend.config_locked();
            let port = match &saved {
                Some(config) => config.server.proxy_port(),
                None => known_port.filter(|_| configured),
            };
            Ok(Update {
                configured: Some(configured),
                proxy_port: Some(port),
                connection: Some((connection.clone(), backend)),
                saved: Some(saved),
                config_locked: Some(locked),
                ..Update::default()
            })
        });
    }

    /// Fetches the latest ricochet package onto the SSH host without installing it, so you can confirm the install.
    pub fn download(&mut self, cx: &mut Context<Self>) {
        self.perform(
            "Checking for the latest ricochet",
            "Download failed",
            cx,
            |backend, progress| {
                let release = Release::latest()?;
                let name = backend
                    .package_name(&release)
                    .unwrap_or_else(|| format!("ricochet {}", release.version));
                progress.activity(format!("Downloading {name}"));
                backend.download_release(&release)?;
                Ok(Update {
                    downloaded: Some(release),
                    ..Update::default()
                })
            },
        );
    }

    pub fn set_up(&mut self, config: ServerConfig, cx: &mut Context<Self>) {
        let saved_port = self.proxy_port;
        let installed = self.installed.is_some();
        let downloaded = self.downloaded.clone();
        self.perform(
            "Checking your settings",
            "Setup failed",
            cx,
            move |backend, progress| {
                let port = config.server.proxy_port().ok_or(AppError::PortInUse {
                    port: 0,
                    holder: None,
                })?;
                // Ricochet itself holds the port it already uses, so only a new port can belong to another app.
                if Some(port) != saved_port && !backend.is_port_free(port) {
                    return Err(AppError::PortInUse {
                        port,
                        holder: backend.port_holder(port),
                    });
                }
                // The proxy reaches the service's environment and this setup's own downloads.
                let environment = backend.proxy_environment(&config.proxy);
                backend.use_proxy(&environment);
                progress.activity("Stopping ricochet");
                backend.service().stop()?;
                match (installed, &downloaded) {
                    (true, _) => {}
                    (false, Some(release)) => {
                        progress.activity(format!("Installing ricochet {}", release.version));
                        backend.install_release(release)?;
                    }
                    (false, None) => {
                        backend.install_latest(&|activity| progress.activity(activity))?
                    }
                }
                progress.activity("Writing your configuration");
                backend.prepare()?;
                backend.save_config(&config, port)?;
                backend.service().write_job(&environment)?;
                progress.activity("Starting ricochet");
                backend.start_server()?;
                backend.wait_until_running(port)?;
                Ok(Update {
                    configured: Some(true),
                    proxy_port: Some(Some(port)),
                    open_dashboard: true,
                    saved: Some(Some(config.clone())),
                    ..Update::default()
                })
            },
        );
    }

    pub fn start(&mut self, cx: &mut Context<Self>) {
        let port = self.proxy_port.unwrap_or(DEFAULT_PORT);
        self.perform(
            "Starting ricochet",
            "Ricochet didn't start",
            cx,
            move |backend, _| {
                backend.start_server()?;
                backend.wait_until_running(port)?;
                Ok(Update::default())
            },
        );
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.perform(
            "Stopping ricochet",
            "Ricochet didn't stop",
            cx,
            |backend, _| {
                backend.service().stop()?;
                Ok(Update::default())
            },
        );
    }

    pub fn restart(&mut self, cx: &mut Context<Self>) {
        let port = self.proxy_port.unwrap_or(DEFAULT_PORT);
        self.perform(
            "Restarting ricochet",
            "Ricochet didn't restart",
            cx,
            move |backend, _| {
                backend.restart_server()?;
                backend.wait_until_running(port)?;
                Ok(Update::default())
            },
        );
    }

    pub fn update_to(&mut self, release: Release, cx: &mut Context<Self>) {
        let port = self.proxy_port.unwrap_or(DEFAULT_PORT);
        let activity = format!("Updating to ricochet {}", release.version);
        self.perform(&activity, "Update failed", cx, move |backend, _| {
            backend.install_release(&release)?;
            let installed = backend.installed();
            if installed.as_ref() != Some(&release) {
                let found = installed.map_or("no version".to_owned(), |found| found.version);
                return Err(AppError::Update(format!(
                    "ricochet reports {found} instead of {} after the update.",
                    release.version
                )));
            }
            backend.prepare()?;
            if backend.service().is_loaded() {
                backend.service().restart()?;
                backend.wait_until_running(port)?;
            }
            Ok(Update {
                installed,
                ..Update::default()
            })
        });
    }

    /// Downloads the latest ricochet-server without configuring or starting it, which **Install and start** does later.
    pub fn install(&mut self, cx: &mut Context<Self>) {
        self.perform(
            "Checking for the latest ricochet",
            "Install failed",
            cx,
            |backend, progress| {
                backend.install_latest(&|activity| progress.activity(activity))?;
                Ok(Update::default())
            },
        );
    }

    /// Stops everything the app started and moves ricochet and its data aside, keeping this app for a fresh setup.
    pub fn uninstall(&mut self, cx: &mut Context<Self>) {
        self.perform(
            "Uninstalling ricochet",
            "Uninstall failed",
            cx,
            |backend, _| {
                backend.service().remove()?;
                backend.uninstall()?;
                Ok(Update {
                    configured: Some(false),
                    proxy_port: Some(None),
                    saved: Some(None),
                    ..Update::default()
                })
            },
        );
    }

    /// Stops ricochet, removes `data` from its home folder, then starts it again if it was running.
    pub fn delete_data(&mut self, data: Vec<crate::backend::Data>, cx: &mut Context<Self>) {
        let port = self.proxy_port.unwrap_or(DEFAULT_PORT);
        self.perform(
            "Deleting ricochet's data",
            "Couldn't delete the data",
            cx,
            move |backend, _| {
                let was_running = backend.service().is_loaded();
                if was_running {
                    backend.service().stop()?;
                }
                let home = backend.paths().home.clone();
                let paths: Vec<_> = data.iter().flat_map(|item| item.paths(&home)).collect();
                backend.remove_data(&paths)?;
                if was_running {
                    backend.start_server()?;
                    backend.wait_until_running(port)?;
                }
                Ok(Update::default())
            },
        );
    }

    /// Runs `work` on its own thread, showing each step it reports, then shows its failure or applies its update.
    fn perform<W>(&mut self, activity: &str, failing: &'static str, cx: &mut Context<Self>, work: W)
    where
        W: Fn(&Arc<dyn Backend>, &Progress) -> Result<Update> + Send + Sync + 'static,
    {
        self.run_work(activity.to_owned(), failing, Arc::new(work), cx);
    }

    fn run_work(
        &mut self,
        activity: String,
        failing: &'static str,
        work: Arc<Work>,
        cx: &mut Context<Self>,
    ) {
        if self.activity.is_some() {
            return;
        }
        self.activity = Some(activity.clone());
        self.failure = None;
        cx.notify();

        let (sender, mut events) = unbounded();
        let backend = self.backend.clone();
        let progress = Progress(sender.clone());
        let thread_work = work.clone();
        std::thread::spawn(move || {
            let result = thread_work(&backend, &progress);
            let _ = sender.unbounded_send(Event::Done(result));
        });

        let mut step = activity.clone();
        let retry: Retry = Box::new(move |this, cx| this.run_work(activity, failing, work, cx));
        let mut retry = Some(retry);
        cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                match event {
                    Event::Activity(next) => {
                        step = next.clone();
                        let shown = this.update(cx, |this, cx| {
                            this.activity = Some(next);
                            cx.notify();
                        });
                        if shown.is_err() {
                            break;
                        }
                    }
                    Event::Done(result) => {
                        let step = step.clone();
                        let retry = retry.take();
                        let _ = this.update(cx, |this, cx| {
                            this.finish(result, failing, &step, retry, cx)
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    fn finish(
        &mut self,
        result: Result<Update>,
        failing: &str,
        step: &str,
        retry: Option<Retry>,
        cx: &mut Context<Self>,
    ) {
        self.activity = None;
        let connecting = self.connecting.take();
        let needs_password = matches!(result, Err(AppError::SudoPassword { .. }));
        self.loading = false;
        self.needs_password =
            needs_password.then(|| connecting.unwrap_or_else(|| self.connection.clone()));
        let succeeded = result.is_ok();
        match result {
            Ok(update) => {
                if let Some(release) = update.downloaded {
                    self.downloaded = Some(release);
                }
                if let Some(release) = update.installed {
                    self.installed = Some(release);
                }
                let remember = update.connection.is_some() || update.configured.is_some();
                if let Some((connection, backend)) = update.connection {
                    self.backend = backend;
                    self.downloaded = None;
                    self.connection = connection;
                    self.installed = None;
                    self.status = ServerStatus::Stopped;
                    self.checking = true;
                }
                if let Some(saved) = update.saved {
                    self.saved = saved;
                    self.generation += 1;
                    if !self.uses_tunnel() {
                        self.backend.close_dashboard();
                    }
                }
                if let Some(locked) = update.config_locked {
                    self.config_locked = locked;
                }
                if let Some(configured) = update.configured {
                    self.is_configured = configured;
                    // The install used the package, and an uninstall needs a new download confirmed.
                    self.downloaded = None;
                }
                if remember {
                    self.store.remember(&self.connection, self.is_configured);
                    self.store.save();
                }
                if let Some(port) = update.proxy_port {
                    self.proxy_port = port;
                    if let (Connection::Ssh { host }, Some(port)) = (&self.connection, port)
                        && self.store.ports.get(host) != Some(&port)
                    {
                        self.store.ports.insert(host.clone(), port);
                        self.store.save();
                    }
                }
                if update.open_dashboard {
                    self.open_dashboard(cx);
                }
            }
            Err(AppError::SudoPassword { wrong: false, .. }) => {
                self.retry = retry;
            }
            Err(error) => {
                // A wrong password keeps what waits for the right one.
                if !matches!(error, AppError::SudoPassword { .. }) {
                    self.retry = None;
                }
                self.log_failure(failing, step, &error);
                let (port_in_use, port_holder) = match &error {
                    AppError::PortInUse { port, holder } => (Some(*port), holder.clone()),
                    _ => (None, None),
                };
                self.failure = Some(Failure {
                    title: failing.to_owned(),
                    message: error.to_string(),
                    port_in_use,
                    port_holder,
                });
            }
        }
        cx.notify();
        self.refresh(true, cx);
        if succeeded && let Some(retry) = self.retry.take() {
            retry(self, cx);
        }
    }

    /// Reads whether ricochet answers, and with `full` what is installed, off the UI thread.
    fn refresh(&mut self, full: bool, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let port = self.proxy_port.unwrap_or(DEFAULT_PORT);
        let known = self.installed.clone();
        let check_config = full && self.is_configured;
        cx.spawn(async move |this, cx| {
            let (installed, status, config_gone) = cx
                .background_executor()
                .spawn(async move {
                    let installed = if full { backend.installed() } else { known };
                    let status = backend.status(installed.is_some(), port);
                    let config_gone = check_config && backend.has_config() == Some(false);
                    (installed, status, config_gone)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                // A poll that started before a full read finished would put back what was installed before it.
                let stale = !full && this.installed != installed;
                if this.activity.is_none() && !stale {
                    this.installed = installed;
                    this.status = status;
                    if full {
                        this.checking = false;
                    }
                    // ricochet's files were deleted outside the app, so it goes back to setup.
                    if config_gone && this.is_configured {
                        this.is_configured = false;
                        this.saved = None;
                        this.proxy_port = None;
                        this.generation += 1;
                        this.store.remember(&this.connection, false);
                        this.store.save();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    async fn watch(this: WeakEntity<Self>, cx: &mut AsyncApp) {
        let started = this.update(cx, |this, cx| {
            if this.loading {
                let connection = this.connection.clone();
                this.switch(connection, cx);
            } else {
                this.refresh(true, cx);
                if this.is_configured {
                    this.start_on_launch(cx);
                }
            }
        });
        if started.is_err() {
            return;
        }
        let mut next_release_check = std::time::Instant::now();
        loop {
            if std::time::Instant::now() >= next_release_check {
                next_release_check += Duration::from_secs(12 * 60 * 60);
                let latest = cx
                    .background_executor()
                    .spawn(async { Release::latest().ok() })
                    .await;
                let updated = this.update(cx, |this, cx| {
                    this.latest = latest;
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
            }
            let polled = this.update(cx, |this, cx| {
                if this.activity.is_none() {
                    this.refresh(false, cx);
                }
            });
            if polled.is_err() {
                return;
            }
            cx.background_executor().timer(Duration::from_secs(3)).await;
        }
    }

    /// Rewrites the service job on launch and starts ricochet, which quitting the app stopped,
    /// restarting it instead when it already runs under a job that changed.
    fn start_on_launch(&mut self, cx: &mut Context<Self>) {
        let port = self.proxy_port.unwrap_or(DEFAULT_PORT);
        self.perform(
            "Starting ricochet",
            "Ricochet didn't start",
            cx,
            move |backend, _| {
                let _ = backend.prepare();
                let environment = backend
                    .load_config()
                    .map(|config| backend.proxy_environment(&config.proxy))
                    .unwrap_or_default();
                backend.use_proxy(&environment);
                let changed = backend.service().write_job(&environment)?;
                if backend.installed().is_none() {
                    return Ok(Update::default());
                }
                if backend.service().is_loaded() {
                    if !changed {
                        return Ok(Update::default());
                    }
                    backend.service().stop()?;
                }
                backend.start_server()?;
                backend.wait_until_running(port)?;
                Ok(Update::default())
            },
        );
    }

    /// Appends the failure to the app's log, so a message cut off on screen can still be read.
    fn log_failure(&self, title: &str, step: &str, error: &AppError) {
        let local = Paths::new();
        let entry = format!(
            "{} {title} while {step} ({}): {error}\n",
            chrono::Utc::now().to_rfc3339(),
            self.connection.name()
        );
        let _ = std::fs::create_dir_all(&local.app_support);
        if let Ok(mut log) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&local.app_log)
        {
            let _ = log.write_all(entry.as_bytes());
        }
    }
}

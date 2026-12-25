# CLAUDE.md

## Shared instructions

Before inspecting repository files, planning, editing, or running project commands, load the latest shared `ricochet-rs` instructions.

1. Use `~/.cache/ricochet-rs/agent-instructions` as the shared checkout.
2. If the checkout is absent, clone `git@github.com:ricochet-rs/agent-instructions.git` there.
3. Fetch `origin/main` and check it out in detached-HEAD mode.
4. Verify that cached `HEAD` exactly matches `origin/main`.
5. Read `instructions/global.md` from the shared checkout.
6. Read `skills/development-flow/SKILL.md` before changing code.

If authentication, synchronization, HEAD validation, or a required read fails, stop before modifying this repository and report the failure clearly.

## Scope

The app is a simple way to install ricochet's Community Edition for local development, and to install and configure ricochet on remote Linux hosts over SSH.
It builds for Apple Silicon macOS, x86_64 Linux and x86_64 Windows.
Never write a `[backend]` section, because content runs as processes on the machine and Kubernetes and containers are out of scope.
The content area in `src/ui/dashboard/` shows a server's own web UI, for the managed server and for any server added by address.
List managed machines and added servers in the one server menu of `SetupView`, and show settings only for a managed machine, so the window never has two switchers that both mean "which server".
List only the machines you connected to in that menu, never every host in the SSH config, which only the add-machine step offers.
Keep that menu open while the managed server starts, stops or restarts, and disable only the other managed machines in it, because the controller runs one operation on one backend and a switch would apply its result to the wrong machine.
End that menu with **Connect to a server**, which adds a running server by its address, and **Install ricochet**, which installs ricochet on this computer or an SSH host, and give each managed machine's row a **Settings** button, because people otherwise can't tell how to add another machine or reach a machine's settings once ricochet is installed.
Arrange instances on the **All instances** page by dragging rows between groups, and keep the groups you made in `servers.json` even when empty, because a group exists only through its instances otherwise and vanishes as you drag its last one out.
Offer OpenID Connect and Entra only: ricochet refuses a SAML assertion consumer URL that is not `https`, and the server here serves `http://localhost`.

## App

Keep `LSUIElement` out of `Support/Info.plist`, because without a Dock icon or ⌘-Tab entry the window falls behind other apps with nothing to bring it back.
Compile the systemd code on every platform, because the SSH backend drives a Linux server's systemd from macOS and Windows too.

## Server process

Run `ricochet-server start` in the foreground under the launch agent or systemd unit, never with `--daemon`, because neither can supervise a process that forks away from it.
Write an absolute `home` and pass `--config`, because launchd starts the job in `/` and ricochet's `home` defaults to the working directory.
Turn on `logs.file_logging`, because launchd appends stdout to its file forever and never rotates it.
Probe the proxy port only when the person changed it, before stopping the server, and with `SO_REUSEADDR` except on Windows, because ricochet's own just-closed connections make its port look taken right after it stops, and Windows lets `SO_REUSEADDR` bind over another app's listener.
Pick ricochet's internal ports at random from the dynamic range 49152 to 65535, never 3000 and 3001, because other development servers hold those.
Keep the ports already saved in `[network]` when saving, because ricochet holds them while it runs, and move a taken one only on this computer, in `LocalBackend::move_taken_ports` while ricochet is stopped.
Stop ricochet on this computer when the app quits, start it again at launch, and leave it running when the app quits to relaunch its update.
Install ricochet on an SSH host from its `.deb` or `.rpm` only after the person confirms the download and then the install on the review step, because a single action must never put a root system service on a server.
Add only a drop-in to the package's `ricochet-server.service`, never a unit of the app's own, so a package upgrade keeps its unit.
Run every command that changes ricochet's package, data or system service on an SSH host as root through `SshShell::script`, feeding a sudo password to `sudo -k -S` on stdin and keeping it in memory only, because the package's data and unit belong to root.
Connect to an SSH host without its sudo password, run read-only checks through `Shell::run_unprivileged`, and ask for the password only when something needs root, because a server set up once should open without asking every launch.
Give ricochet's config on an SSH host to the SSH login with mode 600, and read and write it as that login, because only the system service needs root, and the package's unit runs ricochet as root, which still reads it.
Ask for the sudo password in a dialog that says restarting the `ricochet-server` systemd service requires root, and on a page of its own only during setup, so asking never moves the page or leaves you somewhere you can't navigate from.
Never copy an SSH host's config to this computer, because it holds the sign-in client secret, the email password and the license key.
Give the SSH tunnel its own connection with `ControlPath=none`, because a shared control master takes over the forward, lets `ssh` exit, and keeps the port after the app quits.
Start the server on Windows through a `Run` entry under `HKCU` and `ricochet-launcher.exe`, because that needs no admin rights, and the launcher hides the console window and restarts the server after a crash.
Spawn every process through `command::new`, because Windows flashes a console window for each console program the app runs.
Leave SSH connection sharing off on Windows, because its OpenSSH has no `ControlMaster`.

## Configuration

`ricochet-config.toml` is the only store of the setup form's answers.
Read and write it only through `toml_edit`, never by parsing or assembling TOML text.
Give each config section a `SettingsSection` in `src/config/`, a pane in `src/ui/setup.rs` and a `SetupSection` case in `src/ui/section.rs`, and list it in `ServerConfig`.
Write a key only when it differs from ricochet's default, so a later ricochet default still applies; `auth.default_role` is the exception, because ricochet warns at every sign-in without it.
Show ricochet's own default R repository, `CRAN = https://cran.rpkgs.com`, in the form but never write it, so the person can save it as is.
Sort R repositories by name when saving, because ricochet reads them in name order.

## Proxy

Keep each managed machine's proxy in `[desktop.proxy]` of its `ricochet-config.toml`, a table ricochet ignores, because ricochet has no proxy setting and a remote host can sit behind a different proxy than this computer.
Write nothing for the system choice, so a config without the table follows the machine's own settings.
Give ricochet's service `HTTP_PROXY`, `HTTPS_PROXY` and `NO_PROXY` in both cases, through the launchd job, the systemd unit, the package unit's drop-in on an SSH host or the Windows launcher's `--env` arguments, because launchd, systemd and the `Run` entry start it without the proxy variables of a shell, and R, Python and Git read them from the environment.
Keep the proxy out of command lines and world-readable files, because its URL can hold a password: write the launchd job, the systemd unit and the drop-in readable by their owner only, and hand it to a remote install through stdin.
Always put `localhost`, `127.0.0.1` and `::1` in `NO_PROXY`, and reach ricochet's health check without a proxy, because the app and ricochet talk to each other on this machine.
Read the system proxy from `scutil --proxy` on macOS, the `Internet Settings` registry key on Windows, and `HTTPS_PROXY` elsewhere, including a login shell on an SSH host; PAC files aren't read.
Keep the app's own proxy in `settings.json` next to `servers.json`, readable by its owner only, and show it in the **App settings** dialog, which the server menu opens, because the app may need a proxy to reach a server before any machine is set up.
Send the app's own downloads through `net::download`, which uses that setting.
Leave the webview on the operating system's proxy, which already handles PAC, unless you entered a proxy yourself.
Keep two webviews, one direct and one through the proxy you entered, each with its own data folder and, on macOS, its own data store, because WebView2 takes a proxy only when its environment starts, WKWebView and WebKitGTK keep it in the shared store, and ricochet on `localhost` must never go through it.

## Authentication

Save managed auth only after the person selects **I agree**, because you share your name and email address with ricochet when you sign in through it.
Hold the port at 6188 under managed auth, because Zitadel accepts only `http://localhost:6188/oauth/callback` as the redirect for the Web app in `AuthenticationSettings::managed_provider`.
Warn whenever the form changes the issuer, because ricochet keys each user by the bare OIDC `sub` and gives everyone who signs in through a new identity provider a new account with the default role.
Read and change people with `ricochet-server user --config <file>`, which the app can run beside the server because ricochet writes SQLite directly, and expect `list` to print `No users found.` instead of JSON when nobody has signed in.

## Sandbox

Run `ricochet-server` under `sandbox-exec` on macOS with the profile in `src/service/launchd.rs`, and keep ricochet's source unchanged: every process the server starts inherits the profile.
Start the job through the `ricochet` launcher, which execs `sandbox-exec`, because macOS names a background item after the executable launchd runs.
Never let the profile write `~/Library/LaunchAgents` or `~/.local/bin`, because content could rewrite the job or the binary and leave the sandbox at the next start.
Pass folders to the profile as `-D` parameters rather than writing them into its text, so a path never needs SBPL escaping.
Deny `file-read-data` under `/Users`, never `file-read*`, because R and Python resolve a path by reading the metadata of every parent folder.
Set `HOME` inside ricochet's folder, and point `JULIAUP_DEPOT_PATH` and `UV_PYTHON_INSTALL_DIR` at the real ones, because the server finds juliaup's Julia installs and uv's Pythons through them.

## Content

Show a server's own web UI in the system webview through the `gpui-webview` crate, WKWebView on macOS, WebView2 on Windows and WebKitGTK on Linux, so the app and the server share one UI and every page works through a browser session.
Run the app on X11 on Linux, through XWayland under Wayland, and start GTK before GPUI in `linux_webview::prepare`, because wry embeds WebKitGTK only in an X11 window.
Build every webview with `gpui_webview::WebView::build`, because on Linux it advances GTK's loop from a GPUI timer, which WebKitGTK paints nothing without, and hands wry the Xlib handle it needs instead of GPUI's XCB one.
Put the app's own controls, the server menu, the managed server's status and its actions, in the title bar beside the window buttons on macOS and Windows, and leave the rest of the window to the web UI.
Open and close a managed machine's settings with ⌘, on macOS and Ctrl+, elsewhere, the **Settings…** item in the app menu and the title bar's settings button, through the `ToggleSettings` action registered on the app, because a key binding inside the window never fires while the webview has focus.
Defer the window update in an app-level action handler with `cx.defer`, because GPUI runs the handler while it holds the window and a nested `WindowHandle::update` fails silently.
Open **App settings** with the same shortcut and button when the instance shown has no settings of its own, such as a server added by address, so the shortcut never does nothing.
Hide the webview whenever something else must show over the content area, such as the server menu, because the system draws it above the GPUI window.
Give a title-bar button a hint through `SetupView::with_hint` instead of `.tooltip`, because the hint stays inside the bar while a tooltip reaches below it, under the webview.
Keep Cut, Copy, Paste and Select All in the app's Edit menu as `MenuItem::os_action` items bound to gpui-component's `input` actions, because WKWebView gets ⌘X, ⌘C, ⌘V and ⌘A only through the menu's `cut:`, `copy:`, `paste:` and `selectAll:`, and an item takes its shortcut from its action's key binding.
Leave the web UI out of the workspace while the **App settings** dialog shows, rather than covering it, because the server menu uncovers the web UI when it closes, after the item that opened the dialog has run.
Hand only `http` and `https` links from the webview to the browser, because content on the server can ask to open any URL.
Keep the webview's cookies and storage in the app's data folder, because WebView2 can't write next to the program.
Show an SSH host's web UI at ricochet's `url`, set in its Server settings, and open a tunnel through `Backend::reach_dashboard` only while **Use an SSH tunnel** is on, kept in `[desktop] ssh_tunnel`, a key ricochet ignores, because the app recommends a reverse proxy and never forwards a port unasked.
Show the Server settings instead of the web UI for an SSH host with neither, rather than a page of its own.
Link the AppImage against the system's GTK and WebKitGTK instead of bundling them, because WebKitGTK starts helper processes from fixed paths and needs the system's GLib.

## Uninstall

Move what uninstall removes to the Trash on macOS and the Recycle Bin on Windows, and delete it on a Linux server, which has no Trash; the confirmation says ricochet and all of its folders will be deleted.
Keep the app itself on uninstall; it returns to the setup state so you can install ricochet again.
Leave juliaup's Julia installs and uv's Pythons alone, because the person installed those, not the app.

## Updates

The app updates itself from the latest GitHub release of `ricochet-rs/app`, so keep the release file names in the `justfile` equal to the ones `asset_name` in `src/updater.rs` looks for.
Build releases through `just`, which sets `RICOCHET_APP_VERSION` from the tag; a build without it reports `0.0.0` and never checks for updates.
Update only an installed copy: the `.app` on macOS, the file in `APPIMAGE` on Linux, and the folder the app runs from on Windows.
Leave the running ricochet server alone during an app update, because it runs from the launcher copied into the app's support folder, not from the `.app`.

## renv

Keep `renv_version` in the `justfile` equal to `RENV_VERSION` in ricochet's `utils/vendor-versions.sh`.
Bundle renv in the macOS and Windows builds only, because ricochet's own Linux packages already ship it.
Ricochet installs whichever tarball the app copies, but reinstalls renv only when its own pin changes.

## CI

Run git-sv, commitlint, tests and the Linux and Windows builds on the Linux agent, and only the `.dmg` on `rhea-tart`, whose `tart` backend runs each workflow in a throwaway macOS VM, where `image` names the shell and containers do not exist.
Keep a cron named `securityscan` in the repository's Crow settings, because `securityscan.yaml` runs the trivy scan only on that cron's name.
Pin `mac.yaml` to `agent: rhea-tart`, never `macmini-pat`, because that agent's `local` backend sandboxes every step and denies `hdiutil create` the IOKit access it needs.
Install every tool `mac.yaml` needs beyond git, Homebrew and the Command Line Tools in its build step, as it does rustup and `just`, because each run starts from the clean VM image pinned in `host_vars/rhea.yaml` of `ansible/internal`.
Keep `mac.yaml` free of `depends_on`, and let it poll for the release, because Crow drops a workflow whose dependency does not run, and then no run without a tag could build the `.dmg`.
Never run `mac.yaml` for a `pull_request` event, because a pull request can come from a fork, and its code would run with the release token in reach.
Build the AppImage on Debian bookworm, the oldest Debian that still gets security updates, because the glibc it links against sets the oldest distribution it runs on.
Start a script in a Debian container with `set -eu`, never `-o pipefail`, because Crow runs it with dash.
Cross-compile Windows with cargo-xwin, and hand the release build the shaders `just windows-shaders` compiles with the Windows SDK's `fxc.exe` under Wine through `GPUI_SHADERS_DIR`, because no Windows agent exists and GPUI compiles its Windows shaders only on Windows; a debug build gets empty placeholder shaders that draw nothing.
Sign the Windows executables in a CI step of their own that runs no `just` recipe or other workspace file, because a dependency's build script could read the signing secret in the step that runs Cargo, or change a file that a later step runs.
Run `just lint-windows` beside `just lint`, in `test.yaml` too, because the Linux and macOS lints never compile the Windows-only code.
Keep `linux.yaml` and `windows.yaml` depending on `release`, because `gh release upload` needs the release `release.yaml` creates.
Write Crow metadata in brace form (`${CI_COMMIT_TAG}`) and shell-local variables bare or with `$$`, because Crow expands `${...}` before the shell runs, as ricochet's root `CLAUDE.md` explains.
Make every release step safe to restart: edit the release when it exists, and replace an artifact a previous run uploaded, with `gh release upload --clobber` on the Linux agent and through the GitHub API in the macOS VM, which has no `gh`.
`.gitsv/config.yaml` and `.commitlintrc.json` are copies of ricochet's; change them in both repositories together.

## Style

Write app text in plain, friendly, complete sentences that match the copy already in the app, such as "Enable compression" with "Compress old logs to save disk space.", because clipped label-speak like "The claim that lists each user's groups." reads like a robot.
Leave a setting out of the app when ricochet ignores it on macOS, as it does `resources.default_memory_limit`.
Link to a setting rather than nudging people toward it.
Copy colour tokens from ricochet's `ricochet-ui/style/theme.css` as OKLCH triples, and keep every corner square, because that theme sets `--radius: 0rem`.
Set `ricochet` in lowercase monospace through `prose`, which also renders backticked words in monospace.
Give a scrolling area a fixed pixel height, never `size_full` inside a parent sized by its children, because GPUI resolves the percentage to the content size and the content spills out unclipped.
Stop scroll-wheel propagation on a scrolling area inside the scrolling page, because GPUI scrolls every scroll container under the pointer.
Render long lists such as the log through GPUI's `list` with a `ListState`, because building every row on each render makes the window lag.
Run `just fmt` before every commit, because CI fails on anything `just lint` reports.
Run `just icons` after changing `Support/logo.svg` and commit what it renders, because `just app` and `just appimage` copy those files and need no `rsvg-convert`.

## Hooks

Run `prek run -a` before every commit, because `.crow/lint.yaml` runs the same hooks on every file.
Exclude copied upstream files in both `prek.toml` and `_typos.toml`, because typos walks the repository itself and never sees prek's `exclude`.

## Renovate

Keep the `rust-toolchain` manager disabled in `renovate.json`, because the toolchain follows ricochet's pin by hand.
Hold `gtk` at the version wry's `webkit2gtk` links against, through `allowedVersions` in `renovate.json`, because only one `gtk-sys` may link `gtk-3`.
Hold `wry` at the version `gpui-webview` depends on, through `allowedVersions` in `renovate.json`, because the app hands `gpui_webview::WebView::build` a `wry::WebViewBuilder`, which a second `wry` version can't match.
Leave automerge off for the GPUI crates, because no test renders the UI.

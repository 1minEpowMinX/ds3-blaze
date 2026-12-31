//! The window: the start screen, then the chosen mode's steps. It carries
//! the clicks the ui modules return to the flows, and the flows' actions to
//! the background work.

use crate::elevate;
use crate::flow::closing::{self, Closing, Effect};
use crate::flow::guest::{self, GuestAction, GuestFlow, GuestInput};
use crate::flow::host::{HostAction, HostFlow, HostInput};
use crate::flow::start::{Form, Mode, StartClick};
use crate::flow::step::Click;
use crate::run;
use crate::settings::{self, Settings};
use crate::ui as view;
use crate::ui::frame::Messages;
use crate::ui::mode::{self, Folds, ModeInput};
use crate::ui::steam::{SteamAction, SteamUi};
use ds3_blaze_core::event::Event;
use ds3_blaze_core::hosts;
use ds3_blaze_core::levels::Levels;
use ds3_blaze_core::log;
use ds3_blaze_core::server::ServerHandle;
use ds3_blaze_core::vpn::{self, Adapter};
use ds3_blaze_steam::flow::TunnelRole;
use ds3_blaze_steam::tunnel::{SteamController, SteamState};
use ds3_blaze_steam::{GUEST_IP, HOST_IP, SUBNET_CIDR};
use eframe::egui;
use std::future::Future;
use std::io;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast::error::RecvError;

/// Shortest time between two network checks the window's focus starts.
const REFRESH_INTERVAL: Duration = Duration::from_secs(10);

/// Number of threads that run the server and the window's background work.
// The server serves a handful of players, so a thread per core would idle.
const WORKERS: usize = 2;

/// What the window shows.
enum Screen {
    Start(Form),
    Guest {
        flow: Box<GuestFlow>,
        own: Ipv4Addr,
        /// The host's address as typed.
        host: String,
        /// Why the typed address was refused.
        refused: Option<String>,
        folds: Folds,
    },
    Host {
        flow: Box<HostFlow>,
        folds: Folds,
    },
}

/// Result of work the window started in the background.
enum Done {
    /// `hosts disable` from the start screen or the closing dialog ended,
    /// with the command line's result.
    Restored(io::Result<()>),
    Guest(GuestInput),
    Host(HostInput),
    ServerStarted(io::Result<ServerHandle>),
    /// The running server's state changed.
    Changed,
}

/// The window.
pub struct App {
    settings: Settings,
    settings_path: PathBuf,
    screen: Screen,
    /// The error of saving the settings last, shown until a save succeeds.
    save_error: Option<String>,
    runtime: tokio::runtime::Runtime,
    done_sender: mpsc::Sender<Done>,
    done: mpsc::Receiver<Done>,
    /// The host's running server.
    server: Option<ServerHandle>,
    /// The log file, or the error of opening it.
    log: Result<PathBuf, String>,
    /// Whether a restore from the start screen or the closing dialog runs.
    busy: bool,
    /// What that restore or the last window-side action left to say.
    message: Option<String>,
    /// The command that repeats that restore, when it ran and failed.
    message_command: Option<String>,
    closing: Closing,
    /// Whether the window had the focus at the last frame.
    focused: bool,
    /// Whether the window regained the focus since the mode last read its
    /// network findings again.
    wants_refresh: bool,
    /// When the focus last started a network check.
    refreshed: Option<Instant>,
    /// Integrated Valve Steam Datagram Relay tunnel controller.
    steam: Option<SteamController>,
    steam_ui: SteamUi,
    steam_adapter_was_ready: bool,
    steam_name_applied: bool,
}

impl App {
    /// Returns the window with the settings from [`settings::path`] and the
    /// start screen, logging to a new file.
    ///
    /// # Errors
    ///
    /// Returns the error of starting the runtime the background work uses.
    pub fn new() -> io::Result<App> {
        let settings_path = settings::path();
        let settings = Settings::load(&settings_path);
        let form = start_form(&settings);
        let (done_sender, done) = mpsc::channel();
        let app = App {
            settings,
            settings_path,
            screen: Screen::Start(form),
            save_error: None,
            runtime: tokio::runtime::Builder::new_multi_thread()
                .worker_threads(WORKERS)
                .enable_all()
                .build()?,
            done_sender,
            done,
            server: None,
            log: log::init().map_err(|err| format!("the log file cannot be opened: {err}")),
            busy: false,
            message: None,
            message_command: None,
            closing: Closing::default(),
            focused: true,
            wants_refresh: false,
            refreshed: None,
            steam: None,
            steam_ui: SteamUi::default(),
            steam_adapter_was_ready: false,
            steam_name_applied: false,
        };
        #[cfg(debug_assertions)]
        let app = app.preview();
        Ok(app)
    }

    /// Returns the window showing the preview [`preview::VARIABLE`] names,
    /// with the settings kept in a file of its own, or the window unchanged
    /// while the variable is not set.
    #[cfg(debug_assertions)]
    fn preview(mut self) -> App {
        use crate::preview::{self, Preview};
        let Ok(value) = std::env::var(preview::VARIABLE) else {
            return self;
        };
        let guest = |flow: GuestFlow| Screen::Guest {
            folds: Folds::closed(flow.steps().len()),
            flow: Box::new(flow),
            own: preview::GUEST,
            host: preview::HOST.to_string(),
            refused: None,
        };
        let host = |flow: HostFlow| Screen::Host {
            folds: Folds::closed(flow.steps().len()),
            flow: Box::new(flow),
        };
        let (screen, name, open) = match Preview::parse(&value) {
            Preview::Start => (Screen::Start(preview::start()), "Isaac", None),
            Preview::HostIdle => (
                host(HostFlow::new(
                    preview::HOST,
                    "Isaac".into(),
                    Default::default(),
                )),
                "Isaac",
                None,
            ),
            Preview::Host => (host(preview::host()), "Isaac", None),
            Preview::GuestIdle => (
                guest(GuestFlow::new(
                    preview::GUEST,
                    "Carver".into(),
                    Ipv4Addr::UNSPECIFIED,
                )),
                "Carver",
                None,
            ),
            Preview::Guest => (guest(preview::guest()), "Carver", Some(3)),
            Preview::GuestReady => (guest(preview::guest_ready()), "Carver", None),
        };
        self.settings_path = std::env::temp_dir().join("ds3-blaze-preview.toml");
        self.settings.name = name.into();
        self.screen = screen;
        if let (Some(open), Screen::Guest { folds, .. }) = (open, &mut self.screen) {
            folds.rows[open] = true;
        }
        self
    }

    /// Returns a function that hands a result to the next frame, which it
    /// asks egui to draw.
    fn sink<T: 'static>(
        &self,
        ctx: &egui::Context,
        wrap: fn(T) -> Done,
    ) -> impl Fn(T) + Send + Sync + Clone + 'static {
        let sender = self.done_sender.clone();
        let ctx = ctx.clone();
        move |value| {
            // The receiver lives as long as the window.
            let _ = sender.send(wrap(value));
            ctx.request_repaint();
        }
    }

    /// Runs `work` on the runtime.
    fn spawn(&self, work: impl Future<Output = ()> + Send + 'static) {
        self.runtime.spawn(work);
    }

    /// Starts `hosts disable` through the command line, elevated.
    fn restore_hosts(&mut self, ctx: &egui::Context) {
        self.busy = true;
        self.message = None;
        self.message_command = None;
        let send = self.sink(ctx, Done::Restored);
        self.spawn(async move { send(run::restore_hosts().await) });
    }

    /// Carries out the guest's `actions`.
    fn run_guest(&self, ctx: &egui::Context, actions: Vec<GuestAction>) {
        for action in actions {
            let send = self.sink(ctx, Done::Guest);
            self.spawn(run::guest(action, send));
        }
    }

    /// Carries out the host's `actions`: those on the server and the
    /// settings here, the others on the runtime.
    fn run_host(&mut self, ctx: &egui::Context, actions: Vec<HostAction>) {
        for action in actions {
            match action {
                HostAction::StartServer { advertise, roster } => {
                    let send = self.sink(ctx, Done::ServerStarted);
                    self.spawn(async move { send(run::start_server(advertise, roster).await) });
                }
                HostAction::Rename(ip, name) => {
                    if let Some(server) = &self.server {
                        server.players().set_name(ip, name);
                    }
                }
                HostAction::Allow(ip) => {
                    if let Some(server) = &self.server {
                        server.players().set_allowed(ip, true);
                    }
                }
                HostAction::OnlyAllowed(on) => {
                    if let Some(server) = &self.server {
                        server.players().set_only_allowed(on);
                    }
                }
                HostAction::SaveNames(names) => {
                    self.settings.players = names;
                    self.save();
                }
                HostAction::OpenLogs => self.open_logs(),
                HostAction::StopAndRestore => {
                    if let Some(server) = self.server.take() {
                        server.stop();
                    }
                    let send = self.sink(ctx, Done::Host);
                    self.spawn(
                        async move { send(HostInput::Elevated(run::restore_hosts().await)) },
                    );
                }
                action => {
                    let send = self.sink(ctx, Done::Host);
                    self.spawn(run::host(action, send));
                }
            }
        }
    }

    /// Opens the folder of the log file in Explorer.
    fn open_logs(&mut self) {
        let folder = self
            .log
            .as_ref()
            .ok()
            .and_then(|path| path.parent().map(PathBuf::from));
        self.message_command = None;
        self.message = match folder {
            Some(folder) => std::process::Command::new("explorer")
                .arg(&folder)
                .spawn()
                .err()
                .map(|err| format!("{} cannot be opened: {err}", folder.display())),
            None => self.log.as_ref().err().cloned(),
        };
    }

    /// Keeps the started server and forwards its events to the next frames.
    fn server_started(&mut self, ctx: &egui::Context, result: io::Result<ServerHandle>) {
        let Screen::Host { flow, .. } = &mut self.screen else {
            return;
        };
        let now = Instant::now();
        let handle = match result {
            Ok(handle) => handle,
            Err(err) => {
                let actions = flow.apply(HostInput::Started(Err(err)), now);
                self.run_host(ctx, actions);
                return;
            }
        };
        let mut events = handle.events();
        let mut actions = flow.apply(HostInput::Started(Ok(handle.ports())), now);
        actions.extend(flow.apply(HostInput::Snapshot(handle.snapshot()), now));
        self.server = Some(handle);
        let send_host = self.sink(ctx, Done::Host);
        let send_changed = self.sink(ctx, |()| Done::Changed);
        self.spawn(async move {
            loop {
                match events.recv().await {
                    Ok(Event::Log(line)) => send_host(HostInput::Log(line.to_string())),
                    Ok(Event::Connection(ip)) => send_host(HostInput::Connection(ip)),
                    Ok(Event::LinkCheck(ip)) => send_host(HostInput::LinkCheck(ip)),
                    Ok(Event::Changed) => send_changed(()),
                    // A later snapshot shows whatever the missed events changed.
                    Err(RecvError::Lagged(_)) => send_changed(()),
                    Err(RecvError::Closed) => break,
                }
            }
        });
        self.run_host(ctx, actions);
    }

    /// Takes the results of the background work that ended.
    fn take_done(&mut self, ctx: &egui::Context) {
        while let Ok(done) = self.done.try_recv() {
            let now = Instant::now();
            match done {
                Done::Restored(result) => self.restored(ctx, result),
                // A result for a screen that was left is dropped.
                Done::Guest(input) => {
                    if let Screen::Guest { flow, .. } = &mut self.screen {
                        let actions = flow.apply(input, now);
                        self.run_guest(ctx, actions);
                    }
                }
                Done::Host(input) => {
                    if let Screen::Host { flow, .. } = &mut self.screen {
                        let actions = flow.apply(input, now);
                        self.run_host(ctx, actions);
                    }
                }
                Done::ServerStarted(result) => self.server_started(ctx, result),
                Done::Changed => {
                    if let (Some(server), Screen::Host { flow, .. }) =
                        (&self.server, &mut self.screen)
                    {
                        flow.apply(HostInput::Snapshot(server.snapshot()), now);
                    }
                }
            }
        }
    }

    /// Reads the hosts state after `hosts disable`, says what it found and
    /// closes the window when the closing dialog was waiting for it.
    fn restored(&mut self, ctx: &egui::Context, result: io::Result<()>) {
        self.busy = false;
        if let Screen::Start(form) = &mut self.screen {
            read_again(form);
        }
        let restored = closing::restored(&result, &hosts::status());
        self.message = restored.message;
        self.message_command = restored.command;
        if self.closing.restore_ended(restored.done) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Has the mode read its network findings again once the window regains
    /// the focus, as soon as the mode allows and no sooner than
    /// [`REFRESH_INTERVAL`] after the last such check.
    fn refresh_on_focus(&mut self, ctx: &egui::Context) {
        // Windows's firewall prompt and the administrator prompt both take the
        // focus, and an answer to the former changes the rules the findings
        // were read from.
        let focused = ctx.input(|input| input.viewport().focused).unwrap_or(true);
        if focused && !self.focused {
            self.wants_refresh = true;
        }
        self.focused = focused;
        if !self.wants_refresh {
            return;
        }
        if let Some(at) = self.refreshed {
            let remaining = REFRESH_INTERVAL.saturating_sub(at.elapsed());
            if !remaining.is_zero() {
                ctx.request_repaint_after(remaining);
                return;
            }
        }
        match &mut self.screen {
            Screen::Host { flow, .. } => {
                if let Some(actions) = flow.refresh() {
                    self.wants_refresh = false;
                    if !actions.is_empty() {
                        self.refreshed = Some(Instant::now());
                        self.run_host(ctx, actions);
                    }
                }
            }
            Screen::Guest { flow, .. } => {
                if let Some(actions) = flow.refresh() {
                    self.wants_refresh = false;
                    if !actions.is_empty() {
                        self.refreshed = Some(Instant::now());
                        self.run_guest(ctx, actions);
                    }
                }
            }
            Screen::Start(_) => self.wants_refresh = false,
        }
    }

    /// Holds a close request back while the hosts file points at ds3-blaze,
    /// so the dialog can ask about restoring the EA servers.
    fn hold_close(&mut self, ctx: &egui::Context) {
        if !ctx.input(|input| input.viewport().close_requested()) {
            return;
        }
        let points = hosts::status()
            .as_ref()
            .is_ok_and(hosts::State::has_ds3_blaze_entries);
        if self.closing.request(points) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
    }

    /// Shows the closing dialog while it asks and carries out the answer.
    fn closing_dialog(&mut self, ctx: &egui::Context) {
        if self.closing != Closing::Asking {
            return;
        }
        match view::closing::show(ctx).and_then(|answer| self.closing.answer(answer)) {
            Some(Effect::RestoreHosts) => {
                // The server stops before the hosts file stops pointing at it.
                self.server = None;
                self.restore_hosts(ctx);
            }
            Some(Effect::Close) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            None => {}
        }
    }

    /// Writes the settings, keeping the error to show it.
    fn save(&mut self) {
        self.save_error = self
            .settings
            .save(&self.settings_path)
            .err()
            .map(|err| format!("{}: {err}", self.settings_path.display()));
    }

    /// Saves the name and `mode` and shows that mode's steps for the player
    /// at `own`.
    fn choose(&mut self, mode: Mode, name: String, own: Ipv4Addr) {
        self.settings.name = name.clone();
        self.settings.mode = Some(mode);
        self.settings.own = Some(own);
        self.save();
        let steam_guest_active = self
            .steam
            .as_ref()
            .map(SteamController::snapshot)
            .is_some_and(|s| s.adapter_ready && s.active_role == Some(TunnelRole::Guest));
        self.screen = match mode {
            Mode::Guest => {
                let initial_host = if steam_guest_active {
                    Some(HOST_IP)
                } else {
                    self.settings.host
                };
                let flow = GuestFlow::new(own, name, initial_host.unwrap_or(Ipv4Addr::UNSPECIFIED));
                Screen::Guest {
                    folds: Folds::closed(flow.steps().len()),
                    flow: Box::new(flow),
                    own,
                    host: initial_host
                        .map(|host| host.to_string())
                        .unwrap_or_default(),
                    refused: None,
                }
            }
            Mode::Host => {
                let levels = Levels::installed().unwrap_or_else(|error| {
                    log::write(
                        "window",
                        &format!("progress shows as numbers, no level list: {error}"),
                    );
                    Levels::default()
                });
                let flow =
                    HostFlow::new(own, name, self.settings.players.clone()).with_levels(levels);
                Screen::Host {
                    folds: Folds::closed(flow.steps().len()),
                    flow: Box::new(flow),
                }
            }
        };
    }

    /// Starts the guest's steps for the typed host address, or says why the
    /// address is refused.
    fn connect(&mut self, ctx: &egui::Context) {
        let Screen::Guest {
            flow,
            own,
            host,
            refused,
            folds,
        } = &mut self.screen
        else {
            return;
        };
        let address = match guest::parse_host(host, *own) {
            Ok(address) => address,
            Err(why) => {
                *refused = Some(why);
                return;
            }
        };
        *refused = None;
        **flow = GuestFlow::new(*own, self.settings.name.clone(), address);
        *folds = Folds::closed(flow.steps().len());
        let actions = flow.apply(GuestInput::Click(Click::Connect), Instant::now());
        self.settings.host = Some(address);
        self.save();
        self.run_guest(ctx, actions);
    }
}

/// Checks whether any other network adapter on this PC already holds an address
/// inside [`SUBNET_CIDR`].
fn check_tunnel_subnet_conflict() -> Option<Ipv4Addr> {
    let adapters = vpn::adapters().ok()?;
    let ips: Vec<Ipv4Addr> = adapters
        .into_iter()
        .filter(|a| a.name != ds3_blaze_steam::wintun::ADAPTER_NAME)
        .flat_map(|a| a.ipv4)
        .collect();
    ds3_blaze_steam::subnet_conflict(&ips)
}

/// Sanitizes a Steam persona name into a valid EA/Blaze nickname (4..=16 ASCII
/// letters, digits, `-` or `_`), returning `None` if too short.
fn steam_nickname(persona: &str) -> Option<String> {
    let sanitized: String = persona
        .trim()
        .chars()
        .filter_map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                Some(c)
            } else if c.is_whitespace() {
                Some('_')
            } else {
                None
            }
        })
        .take(16)
        .collect();
    ds3_blaze_core::players::check_nickname(&sanitized)
        .ok()
        .map(|()| sanitized)
}

/// Returns this PC's adapters, as [`vpn::choices`] orders them, and its hosts
/// state or the error of reading it.
fn read_pc() -> (Vec<Adapter>, Result<hosts::State, String>) {
    let adapters = vpn::adapters().map(vpn::choices).unwrap_or_default();
    let hosts = hosts::status().map_err(|err| err.to_string());
    (adapters, hosts)
}

/// Returns the start screen's form for the name and address in `settings`,
/// over what [`read_pc`] reads.
fn start_form(settings: &Settings) -> Form {
    let (adapters, hosts) = read_pc();
    Form::new(settings.name.clone(), settings.own, adapters, hosts)
}

/// Has `form` take what [`read_pc`] reads again.
fn read_again(form: &mut Form) {
    let (adapters, hosts) = read_pc();
    form.update(adapters, hosts);
}

impl eframe::App for App {
    /// Takes finished background work, draws the current screen and carries
    /// out what its clicks ask for.
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.steam.is_none() {
            let repaint_ctx = ctx.clone();
            self.steam = Some(SteamController::spawn(
                elevate::bridge_starter(),
                move || repaint_ctx.request_repaint(),
            ));
        }
        let steam_snap = self
            .steam
            .as_ref()
            .map(SteamController::snapshot)
            .unwrap_or_default();

        // Pre-fill the in-game nickname from the Steam persona once when empty
        // (the player can still override it freely in the start form).
        if steam_snap.steam_state == SteamState::Ready && !self.steam_name_applied {
            self.steam_name_applied = true;
            if let Screen::Start(form) = &mut self.screen
                && form.name.trim().is_empty()
                && let Some(nick) = steam_nickname(&steam_snap.my_name)
            {
                form.name = nick;
            }
        }

        // When the Wintun adapter comes up or goes down, refresh the adapter list
        // and select the tunnel endpoint without overwriting the saved host address.
        if steam_snap.adapter_ready != self.steam_adapter_was_ready {
            self.steam_adapter_was_ready = steam_snap.adapter_ready;
            if let Screen::Start(form) = &mut self.screen {
                read_again(form);
                if steam_snap.adapter_ready {
                    match steam_snap.active_role {
                        Some(TunnelRole::Host) => {
                            form.address = Some(HOST_IP);
                        }
                        Some(TunnelRole::Guest) => {
                            form.address = Some(GUEST_IP);
                        }
                        None => {}
                    }
                }
            }
        }

        self.take_done(&ctx);
        match &mut self.screen {
            Screen::Guest { flow, .. } => {
                flow.apply(GuestInput::Tick, Instant::now());
            }
            Screen::Host { flow, .. } => {
                flow.apply(HostInput::Tick, Instant::now());
            }
            Screen::Start(_) => {}
        }
        self.refresh_on_focus(&ctx);
        self.hold_close(&ctx);
        let messages = Messages {
            errors: [self.message.as_deref(), self.save_error.as_deref()],
            command: self.message_command.as_deref(),
        };
        let mut steam_action = None;
        if !matches!(self.screen, Screen::Start(_)) && view::steam::active_banner(ui, &steam_snap) {
            steam_action = Some(SteamAction::Stop);
        }
        let (start_click, mode) = match &mut self.screen {
            Screen::Start(form) => {
                let (click, s_act) = view::start::screen(
                    ui,
                    form,
                    self.busy,
                    messages,
                    &steam_snap,
                    &mut self.steam_ui,
                );
                if s_act.is_some() {
                    steam_action = s_act;
                }
                (
                    click.map(|click| (click, form.name.clone(), form.address)),
                    ModeInput::default(),
                )
            }
            Screen::Guest {
                flow,
                host,
                refused,
                folds,
                ..
            } => (
                None,
                mode::guest(ui, flow, host, refused.as_deref(), folds, messages),
            ),
            Screen::Host { flow, folds } => (None, mode::host(ui, flow, folds, messages)),
        };
        if let (Some(action), Some(steam)) = (steam_action, &self.steam) {
            match action {
                SteamAction::InitSteam => steam.init_steam(),
                SteamAction::StartHost(peer_id) => {
                    if let Some(ip) = check_tunnel_subnet_conflict() {
                        self.steam_ui.conflict_error = Some(format!(
                            "Another adapter already uses {ip} inside {SUBNET_CIDR}"
                        ));
                    } else {
                        self.steam_ui.conflict_error = None;
                        steam.start_host(peer_id);
                    }
                }
                SteamAction::StartGuest(peer_id) => {
                    if let Some(ip) = check_tunnel_subnet_conflict() {
                        self.steam_ui.conflict_error = Some(format!(
                            "Another adapter already uses {ip} inside {SUBNET_CIDR}"
                        ));
                    } else {
                        self.steam_ui.conflict_error = None;
                        steam.start_guest(peer_id);
                    }
                }
                SteamAction::Stop => steam.stop(),
                SteamAction::RefreshFriends => steam.refresh_friends(),
            }
        }
        self.closing_dialog(&ctx);
        match start_click {
            Some((StartClick::Mode(mode), name, Some(own))) => self.choose(mode, name, own),
            Some((StartClick::RestoreHosts, ..)) => self.restore_hosts(&ctx),
            Some((StartClick::ReadAdapters, ..)) => {
                if let Screen::Start(form) = &mut self.screen {
                    read_again(form);
                }
            }
            _ => {}
        }
        match mode.click {
            // Connect reads the typed address before the steps start.
            Some(Click::Connect) => self.connect(&ctx),
            Some(Click::CopyAddress) => {
                if let Screen::Host { flow, .. } = &self.screen {
                    ctx.copy_text(flow.own().to_string());
                }
            }
            Some(click) => {
                let now = Instant::now();
                // A run that starts or stops leaves the setup card closed.
                let restarts = matches!(click, Click::StartServer | Click::RestoreHosts);
                match &mut self.screen {
                    Screen::Guest { flow, folds, .. } if restarts => {
                        *folds = Folds::closed(flow.steps().len());
                    }
                    Screen::Host { flow, folds } if restarts => {
                        *folds = Folds::closed(flow.steps().len());
                    }
                    _ => {}
                }
                match &mut self.screen {
                    Screen::Guest { flow, .. } => {
                        let actions = flow.apply(GuestInput::Click(click), now);
                        self.run_guest(&ctx, actions);
                    }
                    Screen::Host { flow, .. } => {
                        let actions = flow.apply(HostInput::Click(click), now);
                        self.run_host(&ctx, actions);
                    }
                    Screen::Start(_) => {}
                }
            }
            None => {}
        }
        if mode.back {
            self.screen = Screen::Start(start_form(&self.settings));
        }
    }
}

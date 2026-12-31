//! Drawing of the integrated Steam Networking (Valve SDR) tunnel controls.

use crate::ui::theme::{self, ACCENT, GREEN, ORANGE, RED, STRONG, TEXT, WEAK};
use ds3_blaze_steam::flow::TunnelRole;
use ds3_blaze_steam::tunnel::{SteamSnapshot, SteamState};
use ds3_blaze_steam::{GUEST_IP, HOST_IP, SUBNET_CIDR};
use eframe::egui::{self, Margin, RichText, Stroke, vec2};

/// User action returned by the Steam tunnel UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SteamAction {
    InitSteam,
    StartHost(u64),
    StartGuest(u64),
    Stop,
    RefreshFriends,
}

/// Persistent UI state for the Steam friend picker modal.
#[derive(Default)]
pub struct SteamUi {
    pub picking_for: Option<TunnelRole>,
    pub manual_id: String,
    pub input_error: Option<String>,
    pub conflict_error: Option<String>,
}

/// Draws the Steam Tunnel card on the start screen and, when open, the friend picker window.
pub fn start_card(
    ui: &mut egui::Ui,
    snap: &SteamSnapshot,
    state: &mut SteamUi,
) -> Option<SteamAction> {
    let mut action = None;
    theme::section(ui, "Steam Tunnel (Valve SDR)");

    theme::card().inner_margin(Margin::same(16)).show(ui, |ui| {
        ui.set_width(ui.available_width());

        match &snap.steam_state {
            SteamState::Idle => {
                ui.label(
                    RichText::new(format!(
                        "Optional: play over Valve's relay ({SUBNET_CIDR}) without Radmin/Hamachi."
                    ))
                    .small()
                    .color(WEAK),
                );
                ui.add_space(8.0);
                if ui.button("Connect to Steam").clicked() {
                    action = Some(SteamAction::InitSteam);
                }
                return;
            }
            SteamState::Starting => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Connecting to Steam...").color(WEAK));
                });
                return;
            }
            SteamState::MissingDll(msg) => {
                ui.label(RichText::new(msg).small().color(RED));
                ui.label(
                    RichText::new(
                        "Place Valve's signed steam_api64.dll beside ds3-blaze.exe (see README), or use a VPN/LAN below.",
                    )
                    .small()
                    .color(WEAK),
                );
                ui.add_space(6.0);
                if ui.button("Retry").clicked() {
                    action = Some(SteamAction::InitSteam);
                }
                return;
            }
            SteamState::Unavailable(msg) => {
                ui.label(RichText::new(msg).small().color(RED));
                ui.label(
                    RichText::new(
                        "Start Steam and sign in to use the Steam tunnel, or use a VPN/LAN below.",
                    )
                    .small()
                    .color(WEAK),
                );
                ui.add_space(6.0);
                if ui.button("Retry").clicked() {
                    action = Some(SteamAction::InitSteam);
                }
                return;
            }
            SteamState::Ready => {}
        }

        // Header line: Steam account + SDR status
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("Steam: {}", snap.my_name))
                    .color(STRONG)
                    .strong(),
            );
            ui.label(RichText::new("·").color(WEAK));
            let (badge, color) = if snap.connected {
                ("Connected", GREEN)
            } else if snap.active_role.is_some() {
                ("Active", ORANGE)
            } else if snap.relay_ready {
                ("Valve SDR ready", GREEN)
            } else {
                ("Connecting to SDR...", WEAK)
            };
            ui.label(RichText::new(badge).color(color));
        });

        if let Some(err) = state.conflict_error.as_deref().or(snap.error.as_deref()) {
            ui.add_space(4.0);
            ui.label(RichText::new(err).small().color(RED));
        }

        ui.add_space(8.0);

        if let Some(role) = snap.active_role {
            let role_ip = role.own_ip();
            let ping = snap
                .ping_ms
                .map(|ms| format!(" · {ms} ms"))
                .unwrap_or_default();
            let traffic = if snap.connected {
                format!(
                    " · TX {:.1} KB / RX {:.1} KB",
                    snap.tx_bytes as f64 / 1024.0,
                    snap.rx_bytes as f64 / 1024.0
                )
            } else {
                String::new()
            };
            ui.label(RichText::new(format!("{}{ping}{traffic}", snap.status)).color(TEXT));
            let next_step = match role {
                TunnelRole::Host => "Next: click \"Host a game\" below.",
                TunnelRole::Guest => "Next: click \"Join a friend\" below.",
            };
            ui.label(
                RichText::new(format!(
                    "Tunnel {SUBNET_CIDR} · your IP: {role_ip} · {next_step}"
                ))
                .small()
                .color(WEAK),
            );
            ui.add_space(8.0);
            if ui.button("Stop Steam tunnel").clicked() {
                state.picking_for = None;
                state.conflict_error = None;
                action = Some(SteamAction::Stop);
            }
            return;
        }

        ui.label(
            RichText::new(format!(
                "Step 1: pick your friend to start the tunnel ({SUBNET_CIDR}). Step 2: click Host or Join below."
            ))
            .small()
            .color(WEAK),
        );
        ui.add_space(8.0);

        ui.horizontal(|ui| {
            let enabled = snap.relay_ready;
            if ui
                .add_enabled(
                    enabled,
                    egui::Button::new(format!("Host via Steam ({HOST_IP})")),
                )
                .clicked()
            {
                state.picking_for = Some(TunnelRole::Host);
                state.input_error = None;
                state.conflict_error = None;
                action = Some(SteamAction::RefreshFriends);
            }
            if ui
                .add_enabled(
                    enabled,
                    egui::Button::new(format!("Join friend via Steam ({GUEST_IP})")),
                )
                .clicked()
            {
                state.picking_for = Some(TunnelRole::Guest);
                state.input_error = None;
                state.conflict_error = None;
                action = Some(SteamAction::RefreshFriends);
            }
        });
    });

    // Friend picker floats in a modal window so it never pushes "Host a game" / "Join a friend" off-screen.
    if let Some(role) = state.picking_for {
        let mut open = true;
        let title = match role {
            TunnelRole::Host => "Host via Steam — pick friend to admit",
            TunnelRole::Guest => "Join via Steam — pick host friend",
        };
        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_width(380.0)
            .max_width(380.0)
            .show(ui.ctx(), |ui| {
                ui.label(
                    RichText::new("Only this Steam friend will be connected through the tunnel:")
                        .small()
                        .color(WEAK),
                );
                ui.add_space(6.0);

                egui::ScrollArea::vertical()
                    .max_height(220.0)
                    .show(ui, |ui| {
                        if snap.friends.is_empty() {
                            ui.label(
                                RichText::new("No Steam friends found — enter a SteamID64 below.")
                                    .small()
                                    .color(WEAK),
                            );
                        }
                        for friend in &snap.friends {
                            let tag = if friend.in_ds3 {
                                " [In Dead Space 3]"
                            } else if friend.online {
                                " [Online]"
                            } else {
                                " [Offline]"
                            };
                            let label = format!("{}{tag}", friend.name);
                            let text = if friend.in_ds3 {
                                RichText::new(label).color(ACCENT)
                            } else if friend.online {
                                RichText::new(label).color(TEXT)
                            } else {
                                RichText::new(label).color(WEAK)
                            };
                            if ui.selectable_label(false, text).clicked() {
                                state.picking_for = None;
                                state.input_error = None;
                                action = Some(match role {
                                    TunnelRole::Host => SteamAction::StartHost(friend.steam_id),
                                    TunnelRole::Guest => SteamAction::StartGuest(friend.steam_id),
                                });
                            }
                        }
                    });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut state.manual_id)
                            .hint_text("Or paste SteamID64...")
                            .desired_width(240.0)
                            .margin(vec2(8.0, 5.0)),
                    );
                    if ui.button("Select").clicked() {
                        match state.manual_id.trim().parse::<u64>() {
                            Ok(id) if id > 76_561_197_960_265_728 => {
                                state.picking_for = None;
                                state.input_error = None;
                                action = Some(match role {
                                    TunnelRole::Host => SteamAction::StartHost(id),
                                    TunnelRole::Guest => SteamAction::StartGuest(id),
                                });
                            }
                            _ => {
                                state.input_error = Some("Enter a valid 17-digit SteamID64".into());
                            }
                        }
                    }
                });
                if let Some(err) = &state.input_error {
                    ui.label(RichText::new(err).small().color(RED));
                }
            });
        if !open {
            state.picking_for = None;
        }
    }

    action
}

/// Draws a compact top bar on Host/Guest screens while the Steam tunnel is active.
pub fn active_banner(ui: &mut egui::Ui, snap: &SteamSnapshot) -> bool {
    let Some(role) = snap.active_role else {
        return false;
    };
    let mut stop_clicked = false;
    let accent = if snap.connected { GREEN } else { ORANGE };
    let ip = role.own_ip();
    let ping = snap
        .ping_ms
        .map(|ms| format!(" · {ms} ms"))
        .unwrap_or_default();

    egui::Panel::top("steam_tunnel_bar")
        .frame(
            egui::Frame::new()
                .fill(theme::SURFACE.lerp_to_gamma(accent, 0.10))
                .stroke(Stroke::new(1.0, accent.gamma_multiply(0.35)))
                .inner_margin(Margin::symmetric(14, 7)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("Steam SDR ({ip}): {}{ping}", snap.status))
                        .small()
                        .color(TEXT),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Stop tunnel").clicked() {
                        stop_clicked = true;
                    }
                });
            });
        });

    stop_clicked
}

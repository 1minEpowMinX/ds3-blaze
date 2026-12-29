//! Drawing of the integrated Steam Networking (Valve SDR) tunnel controls.

use crate::ui::theme::{self, ACCENT, GREEN, ORANGE, RED, STRONG, TEXT, WEAK};
use ds3_blaze_steam::tunnel::{SteamSnapshot, TunnelRole};
use ds3_blaze_steam::{GUEST_IP, HOST_IP, SUBNET_CIDR};
use eframe::egui::{self, Margin, RichText, Stroke, vec2};

/// User action returned by the Steam tunnel UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SteamAction {
    StartHost,
    StartGuest(u64),
    Stop,
    RefreshFriends,
}

/// Persistent UI state for the Steam friend picker.
#[derive(Default)]
pub struct SteamUi {
    pub picking_friend: bool,
    pub manual_id: String,
    pub input_error: Option<String>,
}

/// Draws the Steam Tunnel card on the start screen.
pub fn start_card(
    ui: &mut egui::Ui,
    snap: &SteamSnapshot,
    state: &mut SteamUi,
) -> Option<SteamAction> {
    let mut action = None;
    theme::section(ui, "Steam Tunnel (Valve SDR)");

    theme::card().inner_margin(Margin::same(16)).show(ui, |ui| {
        ui.set_width(ui.available_width());

        if !snap.steam_available {
            ui.label(
                RichText::new(&snap.status)
                    .small()
                    .color(WEAK),
            );
            ui.label(
                RichText::new(
                    "Start Steam (with Dead Space 3) to play without Radmin/Hamachi, or use a regular VPN/LAN below.",
                )
                .small()
                .color(WEAK),
            );
            return;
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

        if let Some(err) = &snap.error {
            ui.add_space(4.0);
            ui.label(RichText::new(err).small().color(RED));
        }

        ui.add_space(8.0);

        if let Some(role) = snap.active_role {
            let role_ip = match role {
                TunnelRole::Host => HOST_IP,
                TunnelRole::Guest => GUEST_IP,
            };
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
            ui.label(
                RichText::new(format!("Tunnel subnet {SUBNET_CIDR} · your IP: {role_ip}"))
                    .small()
                    .color(WEAK),
            );
            ui.add_space(8.0);
            if ui.button("Stop Steam tunnel").clicked() {
                state.picking_friend = false;
                action = Some(SteamAction::Stop);
            }
            return;
        }

        ui.label(
            RichText::new(format!(
                "No Radmin/Hamachi needed — routes co-op over Valve's relay ({SUBNET_CIDR})."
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
                state.picking_friend = false;
                action = Some(SteamAction::StartHost);
            }
            if ui
                .add_enabled(
                    enabled,
                    egui::Button::new(format!("Join friend via Steam ({GUEST_IP})")),
                )
                .clicked()
            {
                state.picking_friend = !state.picking_friend;
                if state.picking_friend {
                    action = Some(SteamAction::RefreshFriends);
                }
            }
        });

        if state.picking_friend {
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(6.0);
            ui.label(
                RichText::new("Pick your Steam friend (host):")
                    .small()
                    .color(WEAK),
            );
            ui.add_space(4.0);

            egui::ScrollArea::vertical()
                .max_height(130.0)
                .show(ui, |ui| {
                    for friend in snap.friends.iter().take(25) {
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
                            state.picking_friend = false;
                            state.input_error = None;
                            action = Some(SteamAction::StartGuest(friend.steam_id));
                        }
                    }
                });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut state.manual_id)
                        .hint_text("Or paste SteamID64...")
                        .desired_width(180.0)
                        .margin(vec2(8.0, 5.0)),
                );
                if ui.button("Connect").clicked() {
                    match state.manual_id.trim().parse::<u64>() {
                        Ok(id) if id > 76_561_197_960_265_728 => {
                            state.picking_friend = false;
                            state.input_error = None;
                            action = Some(SteamAction::StartGuest(id));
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
        }
    });

    action
}

/// Draws a compact top bar on Host/Guest screens while the Steam tunnel is active.
pub fn active_banner(ui: &mut egui::Ui, snap: &SteamSnapshot) -> bool {
    let Some(role) = snap.active_role else {
        return false;
    };
    let mut stop_clicked = false;
    let accent = if snap.connected { GREEN } else { ORANGE };
    let ip = match role {
        TunnelRole::Host => HOST_IP,
        TunnelRole::Guest => GUEST_IP,
    };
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

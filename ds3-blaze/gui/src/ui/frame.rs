//! The frame the screens share: the header and the footer of a mode's
//! screen, the scrolled column between them, and the lines the window itself
//! has to say.

use crate::flow::step::{Button, Click};
use crate::ui::{row, theme};
use eframe::egui::{self, Margin, RichText, vec2};

/// Colour of errors the window shows.
pub const ERROR: egui::Color32 = theme::RED;

/// What the window has to say under a screen besides what a flow holds.
#[derive(Clone, Copy, Default)]
pub struct Messages<'a> {
    /// The errors, each on a line of its own.
    pub errors: [Option<&'a str>; 2],
    /// The command that repeats a run that failed, under the errors.
    pub command: Option<&'a str>,
}

/// Draws `messages`: each error, then the command with its copy button.
pub fn messages(ui: &mut egui::Ui, messages: Messages) {
    for error in messages.errors.into_iter().flatten() {
        ui.label(RichText::new(error).color(ERROR));
    }
    if let Some(command) = messages.command {
        row::command(ui, command);
    }
}

/// Draws the header of a mode's screen: Back as an arrow, then `title`;
/// returns whether Back was pressed. `stay` disables Back and says why.
pub fn header(ui: &mut egui::Ui, title: &str, stay: Option<&'static str>) -> bool {
    let mut back = false;
    egui::Panel::top("header")
        .frame(
            egui::Frame::new()
                .fill(theme::BACKGROUND)
                .inner_margin(Margin {
                    left: 16,
                    right: 16,
                    top: 14,
                    bottom: 12,
                }),
        )
        .show(ui, |ui| {
            theme::column(ui, |ui| {
                ui.horizontal(|ui| {
                    let arrow = egui::Button::new(RichText::new("←").size(20.0))
                        .frame(false)
                        .min_size(vec2(30.0, 30.0));
                    let response = ui.add_enabled(stay.is_none(), arrow);
                    let response = match stay {
                        Some(reason) => response.on_disabled_hover_text(reason),
                        None => response.on_hover_text("Back"),
                    };
                    back = response.clicked();
                    ui.add_space(2.0);
                    ui.label(RichText::new(title).heading().color(theme::STRONG));
                });
            });
        });
    back
}

/// Draws the footer of a mode's screen with `messages` above it and the
/// `exit` button at the right, and returns the click the button gave.
pub fn footer(ui: &mut egui::Ui, exit: &Button, messages: Messages) -> Option<Click> {
    let mut click = None;
    egui::Panel::bottom("footer")
        .frame(
            egui::Frame::new()
                .fill(theme::BACKGROUND)
                .inner_margin(Margin::symmetric(16, 12)),
        )
        .show(ui, |ui| {
            theme::column(ui, |ui| {
                self::messages(ui, messages);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if row::action(ui, exit, 32.0) {
                        click = Some(exit.click.clone());
                    }
                });
            });
        });
    click
}

/// Draws `add` in the middle of the window, in the centred column and
/// scrolled when it is taller than the window.
pub fn central(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(theme::BACKGROUND)
                .inner_margin(Margin::symmetric(16, 0)),
        )
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    theme::column(ui, |ui| {
                        ui.add_space(16.0);
                        add(ui);
                        ui.add_space(20.0);
                    });
                });
        });
}

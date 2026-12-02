//! Drawing of the dialog that asks, as the window closes, whether to restore
//! the EA servers first.

use crate::flow::closing::Answer;
use eframe::egui::{self, RichText};

/// Draws the closing dialog, with restoring as the default that Enter picks,
/// and returns the answer the player gave during this frame.
pub fn show(ctx: &egui::Context) -> Option<Answer> {
    let mut answer = None;
    egui::Modal::new(egui::Id::unique("closing")).show(ctx, |ui| {
        ui.label("The hosts file still sends the game to ds3-blaze.");
        ui.label("Restore the EA servers before closing?");
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let default = ui.button(RichText::new("Restore and close").strong());
            default.request_focus();
            if default.clicked() || ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                answer = Some(Answer::Restore);
            }
            if ui.button("Close without restoring").clicked() {
                answer = Some(Answer::Close);
            }
            if ui.button("Cancel").clicked()
                || ui.input(|input| input.key_pressed(egui::Key::Escape))
            {
                answer = Some(Answer::Stay);
            }
        });
    });
    answer
}

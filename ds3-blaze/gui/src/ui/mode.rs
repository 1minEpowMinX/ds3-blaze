//! Drawing of a mode's screen: the header, the banner, the setup rows, the
//! host's session and the footer.

use crate::flow::guest::GuestFlow;
use crate::flow::host::HostFlow;
use crate::flow::step::{Click, Step};
use crate::ui::frame::{self, ERROR, Messages};
use crate::ui::{banner, row, session, theme};
use eframe::egui::{self, RichText, vec2};
use std::time::Duration;

/// How often a running countdown is drawn again.
const TICK: Duration = Duration::from_secs(1);

/// Which parts of a mode's setup card the player opened.
///
/// A mode's screen holds its own, so nothing opened in one mode stays open
/// in the other; starting, connecting and stopping close them all.
#[derive(Default)]
pub struct Folds {
    /// Whether each step's row is open, by position.
    pub rows: Vec<bool>,
    /// Whether the folded "Setup done" line is open; it folds again once a
    /// step needs attention.
    pub setup: bool,
}

impl Folds {
    /// Returns the folds of `rows` steps, all closed.
    pub fn closed(rows: usize) -> Folds {
        Folds {
            rows: vec![false; rows],
            setup: false,
        }
    }
}

/// What the player did on a mode's screen during a frame.
#[derive(Default)]
pub struct ModeInput {
    pub click: Option<Click>,
    pub back: bool,
}

/// Draws the guest's screen and returns what the player did; `host` is bound
/// to the address field, and `refused` says why the typed address was
/// refused.
pub fn guest(
    ui: &mut egui::Ui,
    flow: &GuestFlow,
    host: &mut String,
    refused: Option<&str>,
    folds: &mut Folds,
    messages: Messages,
) -> ModeInput {
    let busy = flow.busy();
    let back = frame::header(ui, &flow.title(), flow.stay());
    let exit = frame::footer(ui, &flow.exit(), messages);
    if busy {
        ui.ctx().request_repaint_after(TICK);
    }
    let mut click = None;
    frame::central(ui, |ui| {
        let mut enter = false;
        let banner = banner::show(ui, &flow.banner(), |ui| {
            let field = egui::TextEdit::singleline(host)
                .hint_text("26.0.0.1")
                .margin(vec2(10.0, 7.0))
                .desired_width(260.0);
            let field = ui.add_enabled(!busy, field);
            enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if let Some(refused) = refused {
                ui.label(RichText::new(refused).color(ERROR));
            }
        });
        let rows = setup(ui, flow.steps(), flow.setup_done(), folds);
        click = exit.or(banner).or(rows);
        if enter && !busy {
            click = Some(Click::Connect);
        }
    });
    ModeInput { click, back }
}

/// Draws the host's screen, with the session while the server runs, and
/// returns what the player did.
pub fn host(
    ui: &mut egui::Ui,
    flow: &HostFlow,
    folds: &mut Folds,
    messages: Messages,
) -> ModeInput {
    let back = frame::header(ui, &flow.title(), flow.stay());
    let exit = frame::footer(ui, &flow.exit(), messages);
    if flow.busy() {
        ui.ctx().request_repaint_after(TICK);
    }
    let mut click = None;
    frame::central(ui, |ui| {
        let banner = banner::show(ui, &flow.banner(), |_| {});
        let rows = setup(ui, flow.steps(), flow.setup_done(), folds);
        let session = flow.session().and_then(|view| session::show(ui, &view));
        click = exit.or(banner).or(rows).or(session);
    });
    ModeInput { click, back }
}

/// Draws the setup section of `steps`, which folds into one line while
/// `done`, and returns the click a row gave.
fn setup(ui: &mut egui::Ui, steps: &[Step], done: bool, folds: &mut Folds) -> Option<Click> {
    theme::section(ui, "Setup");
    folds.setup &= done;
    row::setup(ui, steps, &mut folds.rows, done, &mut folds.setup)
}

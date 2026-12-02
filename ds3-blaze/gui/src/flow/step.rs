//! A step of a mode as the window shows it: the data a row reads, and the
//! clicks it can give back.

use crate::elevate::Exited;
use ds3_blaze_diag::netcheck::{Finding, Fix};
use std::io;
use std::net::Ipv4Addr;
use std::path::PathBuf;

/// Why a button is disabled while a step runs or a prompt is awaited.
pub const BUSY: &str = "Wait until the current step ends";

/// Why the button that ends a mode's changes is disabled before any change.
pub const NOTHING_TO_UNDO: &str = "Nothing to undo yet";

/// What a step says while the administrator prompt is awaited.
pub const PROMPT: &str = "Waiting for Windows to ask for permission";

/// Returns `text` as a sentence: its first letter in upper case.
pub fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => String::new(),
    }
}

/// Where a step stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Waiting,
    Running,
    Ok,
    Warning,
    Failed,
}

/// What a step shows of a failed elevated run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub text: String,
    /// The PowerShell command that repeats the run, when it ran and failed.
    pub command: Option<String>,
}

impl From<&io::Error> for Failure {
    fn from(err: &io::Error) -> Self {
        let exited = err
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<Exited>());
        match exited {
            // The elevated run is hidden and its error output goes nowhere,
            // so the reason shows only when the player runs it by hand.
            Some(exited) => Self {
                text: format!(
                    "{exited}; the command below, run in a PowerShell started as \
                     administrator, shows why"
                ),
                command: Some(exited.command.clone()),
            },
            None => Self {
                text: err.to_string(),
                command: None,
            },
        }
    }
}

/// One line of a step's details.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Detail {
    Text(String),
    /// A check's result, with its fix button when it has one.
    Finding(Finding),
    /// A command to run by hand, with a button that copies it.
    Command(String),
}

impl Detail {
    /// Returns the lines that tell `failure`: its text, prefixed with
    /// `lead` when one is given, then its command.
    pub fn failure(lead: Option<&str>, failure: &Failure) -> Vec<Self> {
        let text = match lead {
            Some(lead) => format!("{lead}{}", failure.text),
            None => failure.text.clone(),
        };
        let mut lines = vec![Self::Text(text)];
        lines.extend(failure.command.clone().map(Self::Command));
        lines
    }
}

/// A button the window draws.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Button {
    pub label: &'static str,
    pub click: Click,
    /// Whether pressing it brings up the administrator prompt.
    pub elevates: bool,
    /// Why the button is disabled, `None` while it is enabled.
    pub disabled: Option<&'static str>,
}

impl Button {
    /// Returns an enabled button that runs nothing elevated.
    pub fn new(label: &'static str, click: Click) -> Button {
        Button {
            label,
            click,
            elevates: false,
            disabled: None,
        }
    }

    /// Returns an enabled button that brings up the administrator prompt.
    pub fn elevated(label: &'static str, click: Click) -> Button {
        Button {
            elevates: true,
            ..Button::new(label, click)
        }
    }

    /// Returns the button that applies `fix`.
    pub fn fix(fix: &Fix) -> Button {
        let label = match fix {
            Fix::GameRule => "Add rule",
            Fix::ProgramRule(_) => "Set rule",
            Fix::PrivateProfile(_) => "Make private",
        };
        Button::elevated(label, Click::Fix(fix.clone()))
    }

    /// Returns the button disabled for `reason` when one is given.
    pub fn disabled_by(self, reason: Option<&'static str>) -> Button {
        Button {
            disabled: reason,
            ..self
        }
    }

    /// Returns whether the button can be pressed.
    pub fn enabled(&self) -> bool {
        self.disabled.is_none()
    }
}

/// Every action a row's buttons and fields can ask for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Click {
    Connect,
    StartServer,
    RestoreHosts,
    Fix(Fix),
    /// Every fix the steps' findings offer, behind one prompt.
    FixAll,
    CheckAgain,
    Allow(Ipv4Addr),
    /// A name typed for a player; an empty one clears the host's name.
    Rename(Ipv4Addr, String),
    /// The player's own name taken in place of the host's.
    UseOffered(Ipv4Addr),
    OnlyAllowed(bool),
    OpenLogs,
    /// The host's VPN address put on the clipboard.
    CopyAddress,
}

/// A step of a mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// The sentence the row shows: what the step will do while it waits,
    /// what is now true once it is done.
    pub summary: String,
    pub status: Status,
    pub details: Vec<Detail>,
    /// The line beside the buttons under the details.
    pub note: Option<String>,
    pub buttons: Vec<Button>,
}

impl Step {
    /// Returns a waiting step saying `summary`, with no details or buttons.
    pub fn new(summary: &str) -> Step {
        Step {
            summary: summary.to_string(),
            status: Status::Waiting,
            details: Vec::new(),
            note: None,
            buttons: Vec::new(),
        }
    }
}

/// Returns the fix of every finding in `steps` that has one, in the order
/// the rows show them, each fix once.
pub fn fixes(steps: &[Step]) -> Vec<Fix> {
    let mut fixes = Vec::new();
    for step in steps {
        for detail in &step.details {
            if let Detail::Finding(Finding { fix: Some(fix), .. }) = detail
                && !fixes.contains(fix)
            {
                fixes.push(fix.clone());
            }
        }
    }
    fixes
}

/// Returns the program whose rule the steps offer to set, from the first
/// [`Fix::ProgramRule`] among [`fixes`].
pub fn program_rule(steps: &[Step]) -> Option<PathBuf> {
    fixes(steps).into_iter().find_map(|fix| match fix {
        Fix::ProgramRule(program) => Some(program),
        Fix::GameRule | Fix::PrivateProfile(_) => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ds3_blaze_diag::netcheck::Severity;

    #[test]
    fn a_failed_run_carries_the_command_that_repeats_it() {
        let exited = Exited {
            code: 1,
            command: "& 'C:\\ds3-blaze-cli.exe' fix game-rule".into(),
        };
        let failure = Failure::from(&io::Error::other(exited.clone()));
        assert_eq!(failure.command, Some(exited.command));
        assert!(
            failure
                .text
                .starts_with("the command line exited with code 1; "),
            "{}",
            failure.text
        );

        let declined = io::Error::new(io::ErrorKind::PermissionDenied, "declined");
        assert_eq!(
            Failure::from(&declined),
            Failure {
                text: "declined".into(),
                command: None
            }
        );
    }

    #[test]
    fn a_sentence_starts_with_a_capital() {
        assert_eq!(
            sentence("the host sees you as Carver"),
            "The host sees you as Carver"
        );
        assert_eq!(sentence(""), "");
    }

    #[test]
    fn the_program_rule_comes_from_the_fixes() {
        let mut step = Step::new("Direct link");
        step.details = vec![Detail::Finding(Finding {
            severity: Severity::Note,
            text: "no rule names the window".into(),
            fix: Some(Fix::ProgramRule(r"C:\ds3-blaze.exe".into())),
        })];
        assert_eq!(program_rule(&[step]), Some(r"C:\ds3-blaze.exe".into()));
        assert_eq!(program_rule(&[Step::new("Network")]), None);
    }
}

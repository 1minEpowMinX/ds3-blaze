//! The elevated command line runs a mode starts: which one is awaited, and
//! what the runs of one start or connection left for its steps.

use crate::flow::step::Failure;
use std::io;

/// Which elevated command line run is awaited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Run {
    /// `prepare`, with the program rule when `rule` holds.
    Prepare {
        rule: bool,
    },
    Fix,
    Restore,
}

/// What a mode does once an elevated run ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// Checks the network again: the program rule or a fix ran, and the
    /// findings show its outcome.
    CheckNetwork,
    /// Reads the hosts file again: `prepare` ran for the hosts entry alone,
    /// or its prompt was declined.
    ReadHosts,
    /// Draws the direct link again: a fix's prompt was declined, and the
    /// findings still hold.
    DrawLink,
    /// Reads the hosts file after restoring the EA servers; the mode first
    /// sets back what the restore ended.
    Restored,
    /// Nothing: no run was awaited.
    Nothing,
}

/// The elevated run a mode awaits and what the runs of one start or
/// connection left.
#[derive(Debug, Default)]
pub struct Elevation {
    awaited: Option<Run>,
    /// The error of the last run, shown if the state it was to change did
    /// not change.
    error: Option<Failure>,
    /// The error of applying the last fix, shown with the direct link.
    fix_error: Option<Failure>,
    /// Whether the hosts entry was written during this start or connection.
    wrote_hosts: bool,
    /// Whether this start or connection asked to set the program rule.
    prepared: bool,
    /// Whether the next hosts state is read after restoring the EA servers.
    restoring: bool,
}

impl Elevation {
    /// Forgets what the runs of the last start or connection left, before a
    /// new one.
    pub fn begin(&mut self) {
        self.wrote_hosts = false;
        self.prepared = false;
        self.error = None;
    }

    /// Returns whether a run is awaited.
    pub fn awaited(&self) -> bool {
        self.awaited.is_some()
    }

    /// Returns whether this start or connection asked to set the program
    /// rule.
    pub fn prepared(&self) -> bool {
        self.prepared
    }

    /// Returns the error of applying the last fix.
    pub fn fix_error(&self) -> Option<&Failure> {
        self.fix_error.as_ref()
    }

    /// Forgets the error of applying the last fix.
    pub fn clear_fix_error(&mut self) {
        self.fix_error = None;
    }

    /// Returns the error of the last run, leaving none.
    pub fn take_error(&mut self) -> Option<Failure> {
        self.error.take()
    }

    /// Returns whether the hosts state read now follows a restore of the EA
    /// servers, so that the next one does not.
    pub fn take_restoring(&mut self) -> bool {
        std::mem::take(&mut self.restoring)
    }

    /// Returns whether the hosts entry is still to be written during this
    /// start or connection, and counts it as written.
    pub fn first_hosts_write(&mut self) -> bool {
        !std::mem::replace(&mut self.wrote_hosts, true)
    }

    /// Awaits `prepare`, with the program rule when `rule` holds.
    pub fn prepare(&mut self, rule: bool) {
        self.prepared |= rule;
        self.awaited = Some(Run::Prepare { rule });
    }

    /// Awaits the run that applies fixes.
    pub fn fix(&mut self) {
        self.awaited = Some(Run::Fix);
        self.fix_error = None;
    }

    /// Awaits the restore of the EA servers.
    pub fn restore(&mut self) {
        self.awaited = Some(Run::Restore);
    }

    /// Takes the end of the awaited run, with its `result`, and returns what
    /// the mode does next.
    pub fn ended(&mut self, result: io::Result<()>) -> Next {
        // A declined prompt changes nothing, while a run that failed may
        // have applied some of several fixes.
        let declined = matches!(&result, Err(err) if err.kind() == io::ErrorKind::PermissionDenied);
        self.error = result.err().as_ref().map(Failure::from);
        match self.awaited.take() {
            Some(Run::Prepare { rule }) if rule && !declined => {
                // The rule's outcome shows in the findings; a run that failed
                // in part shows its command beside them.
                self.fix_error = self.error.clone();
                Next::CheckNetwork
            }
            Some(Run::Prepare { .. }) => Next::ReadHosts,
            Some(Run::Fix) => {
                self.fix_error = self.error.take();
                if declined {
                    Next::DrawLink
                } else {
                    Next::CheckNetwork
                }
            }
            Some(Run::Restore) => {
                self.restoring = true;
                Next::Restored
            }
            None => Next::Nothing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declined() -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "declined"))
    }

    #[test]
    fn the_program_rule_is_checked_unless_its_prompt_was_declined() {
        let mut elevation = Elevation::default();
        elevation.prepare(true);
        assert!(elevation.awaited());
        assert_eq!(elevation.ended(Ok(())), Next::CheckNetwork);
        assert!(!elevation.awaited());
        assert!(elevation.prepared());

        elevation.prepare(true);
        assert_eq!(elevation.ended(declined()), Next::ReadHosts);
        assert_eq!(elevation.fix_error(), None);
        assert!(elevation.take_error().is_some());
    }

    #[test]
    fn a_failed_fix_stays_for_the_direct_link() {
        let mut elevation = Elevation::default();
        elevation.fix();
        assert_eq!(
            elevation.ended(Err(io::Error::other("no"))),
            Next::CheckNetwork
        );
        assert!(elevation.fix_error().is_some());
        assert_eq!(elevation.take_error(), None);

        elevation.fix();
        assert_eq!(elevation.fix_error(), None);
        assert_eq!(elevation.ended(declined()), Next::DrawLink);
    }

    #[test]
    fn a_restore_marks_the_next_hosts_state_once() {
        let mut elevation = Elevation::default();
        elevation.restore();
        assert_eq!(elevation.ended(Ok(())), Next::Restored);
        assert!(elevation.take_restoring());
        assert!(!elevation.take_restoring());
        assert_eq!(elevation.ended(Ok(())), Next::Nothing);
    }

    #[test]
    fn the_hosts_entry_is_written_once_per_start() {
        let mut elevation = Elevation::default();
        elevation.prepare(true);
        assert!(elevation.first_hosts_write());
        assert!(!elevation.first_hosts_write());
        elevation.begin();
        assert!(elevation.first_hosts_write());
        assert!(!elevation.prepared());
    }
}

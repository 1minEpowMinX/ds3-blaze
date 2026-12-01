//! Turning check results into what a step shows.

use crate::elevate::Failure;
use crate::flow::banner;
use crate::flow::step::{Detail, Status, Step};
use ds3_blaze_diag::netcheck::{Finding, Fix, Severity};
use ds3_blaze_diag::reach::{Report, Stage};

/// What a network check runs for, which decides what follows its result.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Purpose {
    /// A step of starting or connecting, or the check after a fix: the steps
    /// go on.
    #[default]
    Steps,
    /// "Fix it" or a finding's fix button: the fixes still offered afterwards
    /// run, `None` standing for every fix.
    Fix(Option<Fix>),
    /// The window regained focus: the findings are read again and nothing
    /// follows.
    Refresh,
}

/// Returns the fixes a [`Purpose::Fix`] for `requested` runs when the steps
/// offer `offered`: all of them for `None`, otherwise `requested` while it is
/// still offered.
pub fn fixes_to_apply(requested: Option<Fix>, offered: Vec<Fix>) -> Vec<Fix> {
    match requested {
        None => offered,
        Some(fix) => offered
            .into_iter()
            .filter(|offered| *offered == fix)
            .collect(),
    }
}

/// Returns `findings` as details.
pub fn details(findings: &[Finding]) -> Vec<Detail> {
    findings.iter().cloned().map(Detail::Finding).collect()
}

/// Returns `text` as a sentence: its first letter in upper case.
pub fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => String::new(),
    }
}

/// Puts `findings` at the head of `step`'s details and, unless the step runs
/// or ended well, makes the number of issues among them its summary and the
/// step a warning.
///
/// An issue is a warning, a problem or a finding that offers a fix. A waiting
/// step takes the findings only when they hold an issue. A step that failed
/// moves its summary into the details, after the findings.
pub fn add_findings(step: &mut Step, findings: &[Finding]) {
    // A note that offers a fix counts too: a waiting step without issues
    // counts as done, and the setup card then folds over the fix.
    let issues = findings
        .iter()
        .filter(|finding| {
            matches!(finding.severity, Severity::Warning | Severity::Problem)
                || finding.fix.is_some()
        })
        .count();
    // Clean findings on a step that has not run would read as its own
    // results.
    if issues == 0 && step.status == Status::Waiting {
        return;
    }
    let mut lines = details(findings);
    lines.append(&mut step.details);
    step.details = lines;
    if issues == 0 || matches!(step.status, Status::Running | Status::Ok) {
        return;
    }
    if step.status == Status::Failed {
        let failure = std::mem::take(&mut step.summary);
        step.details.insert(findings.len(), Detail::Text(failure));
    }
    // The issues name what to change, so the step asks for a fix rather
    // than reporting a failure.
    step.status = Status::Warning;
    step.summary = banner::things_to_fix(issues);
}

/// Makes `failure`'s text the summary of `step`, a step that failed, with
/// its command at the end of the details; without a failure, `text` is the
/// summary.
pub fn show_failure(step: &mut Step, failure: Option<Failure>, text: String) {
    match failure {
        Some(failure) => {
            step.summary = sentence(&failure.text);
            step.details.extend(failure.command.map(Detail::Command));
        }
        None => step.summary = sentence(&text),
    }
}

/// Returns a `reach` stage as a finding: ok when it passed, a warning for a
/// failed nickname stage, a problem for any other failure.
pub fn report_finding(report: &Report) -> Finding {
    let (severity, text) = match &report.result {
        Ok(text) => (Severity::Ok, text),
        Err(text) if report.stage == Stage::Nickname => (Severity::Warning, text),
        Err(text) => (Severity::Problem, text),
    };
    Finding {
        severity,
        text: format!("{}: {text}", report.stage),
        fix: None,
    }
}

/// Returns the first stage of `reports` other than the nickname stage that
/// failed.
pub fn first_failure(reports: &[Report]) -> Option<&Report> {
    reports
        .iter()
        .find(|report| report.stage != Stage::Nickname && report.result.is_err())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ds3_blaze_diag::netcheck::Fix;

    fn finding(severity: Severity) -> Finding {
        Finding {
            severity,
            text: String::new(),
            fix: None,
        }
    }

    #[test]
    fn issues_lead_a_step_that_waits_or_failed() {
        let findings = [finding(Severity::Ok), finding(Severity::Warning)];
        let mut waiting = Step::new("Direct link");
        add_findings(&mut waiting, &findings);
        assert_eq!(waiting.status, Status::Warning);
        assert_eq!(waiting.summary, "1 thing to fix on this PC");
        assert_eq!(waiting.details.len(), 2);

        let mut failed = Step::new("Direct link");
        failed.status = Status::Failed;
        failed.summary = "no answer".into();
        add_findings(&mut failed, &findings);
        assert_eq!(failed.status, Status::Warning);
        assert_eq!(failed.details[2], Detail::Text("no answer".into()));

        let mut working = Step::new("Direct link");
        working.status = Status::Ok;
        working.summary = "both ways".into();
        add_findings(&mut working, &findings);
        assert_eq!(working.summary, "both ways");
        assert_eq!(working.details.len(), 2);
    }

    #[test]
    fn a_waiting_step_takes_findings_only_with_an_issue_among_them() {
        let mut waiting = Step::new("Direct link");
        add_findings(
            &mut waiting,
            &[finding(Severity::Ok), finding(Severity::Ok)],
        );
        assert_eq!(waiting, Step::new("Direct link"));

        let mut running = Step::new("Direct link");
        running.status = Status::Running;
        add_findings(&mut running, &[finding(Severity::Ok)]);
        assert_eq!(running.details.len(), 1);
    }

    #[test]
    fn a_note_that_offers_a_fix_counts_as_a_thing_to_fix() {
        let note = Finding {
            severity: Severity::Note,
            text: "rule admits any address".into(),
            fix: Some(Fix::GameRule),
        };
        let mut waiting = Step::new("Direct link");
        add_findings(&mut waiting, &[finding(Severity::Ok), note]);
        assert_eq!(waiting.status, Status::Warning);
        assert_eq!(waiting.summary, "1 thing to fix on this PC");
        assert_eq!(waiting.details.len(), 2);
        assert_eq!(crate::flow::step::fixes(&[waiting]), [Fix::GameRule]);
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
    fn a_failed_nickname_is_a_warning_and_not_a_failure() {
        let nickname = Report {
            stage: Stage::Nickname,
            result: Err("refused".into()),
        };
        let blaze = Report {
            stage: Stage::Blaze,
            result: Err("no answer".into()),
        };
        assert_eq!(report_finding(&nickname).severity, Severity::Warning);
        assert_eq!(report_finding(&blaze).severity, Severity::Problem);
        assert_eq!(first_failure(std::slice::from_ref(&nickname)), None);
        assert_eq!(first_failure(&[nickname, blaze.clone()]), Some(&blaze));
    }
}

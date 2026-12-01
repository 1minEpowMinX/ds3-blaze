# One firewall rule per copy: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the firewall rules Windows's prompt adds for `ds3-blaze.exe` with one rule per copy that admits only `netcheck::admitted_remote`, added before the server or the exchange opens a port, as the design specified. Built: the design file is gone, and [gui.md](../design/gui.md) (Network findings and fixes, Elevation) and [network-checks.md](../guides/network-checks.md) hold its substance.

**Architecture:** `diag` learns to tell rules apart (the internal name of the rules Windows's prompt adds) and gains `Fix::ProgramRule`, whose removals a pure function, `fix::program_rule_plan`, picks. The command line gains `fix program-rule` (old name kept as an alias) and `prepare`. Each window flow runs `prepare` from its hosts step, so the hosts entry and the rule take one administrator prompt.

**Tech Stack:** Rust 2024 workspace in `ds3-blaze/` (`diag`, `cli` with `clap` derive, `gui` with `eframe`), Windows PowerShell 5.1 NetSecurity cmdlets.

## Global Constraints

- Work on the branch `feat/firewall-rules`, made from `main` after merging `docs/firewall-rules-design`; merge back with `git merge --no-ff`.
- Every commit follows Conventional Commits with a type from `$Types` in `tools\check-commits.ps1`; the hooks (`git config core.hooksPath .githooks`) run `tools\check-clean.ps1` and the naming check.
- Before each commit, from `ds3-blaze/`: `cargo fmt --check`, `cargo clippy --locked --all-targets --all-features -- -D warnings`, `cargo test --locked`.
- Rust docstrings: third person, one summary sentence, facts about the implementation only; a reason goes into a comment beside the statement it explains.
- Documents: British spelling as in `gui.md`, no chains of dashes, values named by their constant rather than copied.
- Release: this is part of 0.3.0; `ds3-blaze/Cargo.toml` already holds `0.3.0`.

---

### Task 0: Branch

- [ ] **Step 1: Merge the design and branch off**

```bash
git switch main
git merge --no-ff docs/firewall-rules-design -m "Merge branch 'docs/firewall-rules-design'"
git switch -c feat/firewall-rules
```

Expected: the hooks print `naming check passed`.

---

### Task 1: Read the rules' internal names

**Files:**
- Modify: `ds3-blaze/diag/src/netcheck.rs` (the `SCRIPT` constant, `Rule`, `Records::parse`, `check_firewall`, `check_blocks`, the tests' `rule` helper)

**Interfaces:**
- Produces: `Rule::id: String`; `pub const OWN_PREFIX: &str = "ds3-blaze: "`; `Rule::from_prompt(&self) -> bool`; `Rule::ours(&self) -> bool`; `Rule::owned(&self) -> bool`; `pub fn is_ds3_blaze_exe(program: &str) -> bool`; `pub fn same_path(program: &str, path: &Path) -> bool`; `pub fn same_folder(program: &str, path: &Path) -> bool`.

- [ ] **Step 1: Write the failing tests** (in `netcheck.rs`'s `mod tests`)

```rust
    #[test]
    fn parse_reads_the_rules_internal_name() {
        let records = Records::parse(
            "RULE|d:\\games\\ds3\\ds3-blaze.exe|ds3-blaze|Inbound|Allow|True|Private, Public|TCP|Any|Any|\
             TCP Query User{E9BAF71F-3FDD-4F15-A476-C788670C037D}d:\\games\\ds3\\ds3-blaze.exe\r\n\
             RULE|Any|ds3-blaze: allow UDP 3659 (game P2P)|Inbound|Allow|True|Any|UDP|3659|LocalSubnet|\r\n",
        );
        let prompted = &records.rules[0];
        assert!(prompted.from_prompt());
        assert!(!prompted.ours());
        assert!(prompted.owned());
        let game = &records.rules[1];
        assert_eq!(game.id, "");
        assert!(game.ours());
        assert!(!game.owned(), "the game rule names no ds3-blaze executable");
    }

    #[test]
    fn paths_compare_as_windows_writes_them() {
        let path = Path::new(r"D:\Игры\DS3\ds3-blaze.exe");
        assert!(same_path(r"d:\игры\ds3\ds3-blaze.exe", path));
        assert!(same_folder(r"d:\игры\ds3\ds3-blaze-cli.exe", path));
        assert!(!same_folder(r"d:\игры\ds3-0.2.0\ds3-blaze.exe", path));
        assert!(is_ds3_blaze_exe(r"C:\x\DS3-Blaze-CLI.EXE"));
        assert!(!is_ds3_blaze_exe(r"C:\x\deadspace3.exe"));
    }
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test --locked -p ds3-blaze-diag paths_compare parse_reads_the_rules`
Expected: compile errors, `from_prompt`, `same_path` and the others not found.

- [ ] **Step 3: Add the field to the script and the record**

In the `SCRIPT` docstring, the `RULE` line becomes:

```rust
/// `RULE|program|name|direction|action|enabled|profiles|protocol|local ports|remote addresses|id`
```

In `SCRIPT`, the program branch's line ends with the rule's internal name, and the COM branch's with an empty field:

```powershell
        "RULE|$(Clean $program)|$(Clean $_.DisplayName)|$($_.Direction)|$($_.Action)|$($_.Enabled)|$(Clean $_.Profile)|$(Clean $ports.Protocol)|$(Clean $ports.LocalPort)|$(Clean ($_ | Get-NetFirewallAddressFilter).RemoteAddress)|$(Clean $_.Name)"
```

```powershell
    "RULE|$(Clean $program)|$(Clean $_.Name)|Inbound|$action|$($_.Enabled)|$(Clean $scope)|UDP|$(Clean $_.LocalPorts)|$(Clean $remote)|"
```

In `Rule`, after `remote`:

```rust
    /// The rule's internal name, `Get-NetFirewallRule`'s `Name`; empty for the
    /// rules read through the firewall's COM API.
    pub id: String,
```

In `Records::parse`, the `"RULE"` arm gains `id: field(10),`. In the tests' `rule` helper, add `id: String::new(),`; add the same line to any other `Rule { … }` literal the compiler names.

- [ ] **Step 4: Add the predicates and the path helpers**

Beside `LOCAL_SUBNET`:

```rust
/// Start of the display name of every rule [`crate::fix`] adds.
pub const OWN_PREFIX: &str = "ds3-blaze: ";

/// Starts of the internal names Windows gives the rules its prompt adds.
const PROMPT_IDS: [&str; 2] = ["TCP Query User{", "UDP Query User{"];
```

In `impl Rule`:

```rust
    /// Returns whether Windows added the rule when it asked to let the
    /// program through, by the start of its internal name.
    pub fn from_prompt(&self) -> bool {
        PROMPT_IDS.iter().any(|start| self.id.starts_with(start))
    }

    /// Returns whether [`crate::fix`] added the rule, by the start of its
    /// display name.
    pub fn ours(&self) -> bool {
        self.name.starts_with(OWN_PREFIX)
    }

    /// Returns whether ds3-blaze may remove the rule: it names a ds3-blaze
    /// executable and was added by [`crate::fix`] or by Windows's prompt.
    pub fn owned(&self) -> bool {
        is_ds3_blaze_exe(&self.program) && (self.ours() || self.from_prompt())
    }
```

After `missing_remote`:

```rust
/// Returns whether the file name of `program` is a ds3-blaze executable's,
/// `ds3-blaze*.exe`, in any case.
pub fn is_ds3_blaze_exe(program: &str) -> bool {
    let file = Path::new(program)
        .file_name()
        .map(|file| file.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    file.starts_with("ds3-blaze") && file.ends_with(".exe")
}

/// Returns whether the rule's program `program` is `path`, in any case.
pub fn same_path(program: &str, path: &Path) -> bool {
    // Windows writes the prompt's rules in lower case, letters outside ASCII
    // included.
    program.to_lowercase() == path.to_string_lossy().to_lowercase()
}

/// Returns whether the rule's program `program` lies in the folder holding
/// `path`, in any case.
pub fn same_folder(program: &str, path: &Path) -> bool {
    match (Path::new(program).parent(), path.parent()) {
        (Some(folder), Some(own)) => {
            folder.to_string_lossy().to_lowercase() == own.to_string_lossy().to_lowercase()
        }
        _ => false,
    }
}
```

- [ ] **Step 5: Match the executables through `same_path`**

In `check_firewall`, the `runs_server` closure becomes:

```rust
        let runs_server = |rule: &Rule| same_path(&rule.program, server);
```

In `check_blocks`, the last condition of the filter becomes:

```rust
            && same_path(&rule.program, checker)
```

- [ ] **Step 6: Run the tests**

Run: `cargo test --locked -p ds3-blaze-diag`
Expected: all pass, the two new tests among them.

- [ ] **Step 7: Commit**

```bash
git add ds3-blaze/diag/src/netcheck.rs
git commit -m "feat(diag): read the firewall rules' internal names" -m "Read each rule's internal name with the rule, which tells the rules Windows's prompt adds apart from the others, and compare a rule's program with an executable in any case, letters outside ASCII included, as Windows writes the prompt's rules in lower case."
```

---

### Task 2: `Fix::ProgramRule` and its plan

**Files:**
- Modify: `ds3-blaze/diag/src/netcheck.rs` (`Fix`, `check_firewall`, tests naming `Fix::ServerRule`)
- Modify: `ds3-blaze/diag/src/fix.rs` (all of it)
- Modify: `ds3-blaze/cli/src/main.rs`, `ds3-blaze/gui/src/elevate.rs`, `ds3-blaze/gui/src/flow/step.rs` (the rename only; command strings stay until Task 4)

**Interfaces:**
- Consumes: `Rule::{id, owned, from_prompt}`, `OWN_PREFIX`, `same_path`, `same_folder` (Task 1).
- Produces: `Fix::ProgramRule(PathBuf)` (replaces `Fix::ServerRule`); `pub fn program_rule_plan(rules: &[Rule], program: &Path) -> Vec<String>`; `pub fn script(fix: &Fix, rules: &[Rule]) -> String`; `rule_name(&Fix::ProgramRule(p))` is `ds3-blaze: allow <file name>`.

- [ ] **Step 1: Write the failing tests** (in `fix.rs`'s `mod tests`, which gains `use crate::netcheck::Rule;` and `use std::path::Path;`)

```rust
    fn owned_rule(program: &str, name: &str, id: &str, allow: bool) -> Rule {
        Rule {
            program: program.into(),
            name: name.into(),
            inbound: true,
            allow,
            enabled: true,
            profiles: "Any".into(),
            protocol: "Any".into(),
            local_ports: "Any".into(),
            remote: "Any".into(),
            id: id.into(),
        }
    }

    #[test]
    fn program_rule_plan_keeps_one_copy_and_the_players_rules() {
        let program = Path::new(r"D:\Games\ds3-blaze-0.3.0\ds3-blaze.exe");
        let rules = [
            owned_rule(r"d:\games\ds3-blaze-0.3.0\ds3-blaze.exe", "ds3-blaze", "TCP Query User{A}", true),
            owned_rule(r"d:\games\ds3-blaze-0.3.0\ds3-blaze.exe", "ds3-blaze", "UDP Query User{B}", false),
            owned_rule(r"D:\Games\ds3-blaze-0.2.0\ds3-blaze.exe", "ds3-blaze: allow ds3-blaze.exe (server)", "{C}", true),
            owned_rule(r"d:\games\ds3-blaze-0.2.0\ds3-blaze.exe", "ds3-blaze", "TCP Query User{D}", true),
            owned_rule(r"D:\Games\ds3-blaze-0.3.0\ds3-blaze.exe", "ds3-blaze: allow ds3-blaze.exe (server)", "{E}", true),
            owned_rule(r"D:\Games\ds3-blaze-0.3.0\ds3-blaze-cli.exe", "ds3-blaze: allow ds3-blaze-cli.exe", "{F}", true),
            owned_rule(r"D:\Games\ds3-blaze-0.3.0\ds3-blaze.exe", "My ds3 rule", "{G}", false),
            owned_rule(r"C:\Steam\deadspace3.exe", "Dead Space 3", "{H}", true),
        ];
        assert_eq!(
            program_rule_plan(&rules, program),
            ["TCP Query User{A}", "UDP Query User{B}", "{C}", "TCP Query User{D}", "{E}"]
        );
    }

    #[test]
    fn program_rule_removes_the_plans_rules_then_adds_one() {
        let program = PathBuf::from(r"C:\Games\O'Brien's\ds3-blaze.exe");
        let rules = [owned_rule(
            r"c:\games\o'brien's\ds3-blaze.exe",
            "ds3-blaze",
            "TCP Query User{A}c:\\games\\o'brien's\\ds3-blaze.exe",
            true,
        )];
        let script = script(&Fix::ProgramRule(program), &rules);
        let remove = script
            .find(r"Remove-NetFirewallRule -Name 'TCP Query User{A}c:\games\o''brien''s\ds3-blaze.exe'")
            .expect("the prompt's rule is removed");
        let add = script
            .find("New-NetFirewallRule -DisplayName 'ds3-blaze: allow ds3-blaze.exe'")
            .expect("one rule is added");
        assert!(remove < add, "{script}");
        assert!(script.contains(r"-Program 'C:\Games\O''Brien''s\ds3-blaze.exe'"));
    }
```

Replace the tests that name `Fix::ServerRule` in `fix.rs`:

- `rule_names_share_one_pattern`: the second assertion becomes `rule_name(&Fix::ProgramRule(PathBuf::from(r"C:\Games\ds3-blaze.exe")))` equal to `Some("ds3-blaze: allow ds3-blaze.exe".into())`.
- `every_rule_admits_the_local_subnet_and_the_vpn_networks_only` and `every_script_stops_without_administrator_rights`: `Fix::ProgramRule(…)` in place of `Fix::ServerRule(…)`, and `script(&fix, &[])` in place of `script(&fix)`.
- `game_rule_opens_the_game_port` and `private_profile_changes_the_adapter_holding_the_address`: `script(…, &[])`.
- Delete `server_rule_quotes_the_program_path`; the new script test covers the quoting.

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test --locked -p ds3-blaze-diag fix::`
Expected: compile errors, `ProgramRule` and `program_rule_plan` not found.

- [ ] **Step 3: Rename the variant**

In `netcheck.rs`, the variant of `Fix`:

```rust
    /// Makes the firewall rule of the ds3-blaze executable at this path the
    /// only one of ds3-blaze's for its copy, as
    /// [`crate::fix::program_rule_plan`] picks the rules it removes.
    ProgramRule(PathBuf),
```

In `check_firewall`, `fix: Fix::ProgramRule(server.to_path_buf()),`. In the tests of `netcheck.rs`, every `Fix::ServerRule` becomes `Fix::ProgramRule`. In `cli/src/main.rs`, `gui/src/elevate.rs` and `gui/src/flow/step.rs`, every `Fix::ServerRule` becomes `Fix::ProgramRule`, leaving the command strings (`server-rule`, `--server-rule`) as they are; in `step.rs` the label match becomes:

```rust
            Fix::GameRule => "Add rule",
            Fix::ProgramRule(_) => "Set rule",
```

- [ ] **Step 4: Write the plan and the script in `fix.rs`**

The imports become:

```rust
use crate::netcheck::{self, Fix, OWN_PREFIX, Rule, admitted_remote, same_folder, same_path};
use crate::p2p::GAME_PORT;
use crate::powershell::{self, ACCESS_DENIED};
use std::io;
use std::path::Path;
```

`rule_name` becomes:

```rust
/// Returns the display name of the firewall rule `fix` adds, or `None` when it
/// adds none.
///
/// Every name reads `ds3-blaze: allow <what the rule opens>`, so the rules sort
/// together in the firewall's list: the game's port and its purpose for the
/// game rule, the program's file name for the program rule.
pub fn rule_name(fix: &Fix) -> Option<String> {
    let opens = match fix {
        Fix::GameRule => format!("UDP {GAME_PORT} (game P2P)"),
        Fix::ProgramRule(program) => program
            .file_name()
            .unwrap_or(program.as_os_str())
            .to_string_lossy()
            .into_owned(),
        Fix::PrivateProfile(_) => return None,
    };
    Some(format!("{OWN_PREFIX}allow {opens}"))
}
```

After `rule_name`:

```rust
/// Returns the internal names of the rules among `rules` that the program
/// rule for `program` removes: every owned rule Windows's prompt added, and
/// every owned rule [`rule_name`] names for `program` itself or for a program
/// in another folder.
pub fn program_rule_plan(rules: &[Rule], program: &Path) -> Vec<String> {
    rules
        .iter()
        .filter(|rule| {
            rule.owned()
                && !rule.id.is_empty()
                && (rule.from_prompt()
                    || same_path(&rule.program, program)
                    || !same_folder(&rule.program, program))
        })
        .map(|rule| rule.id.clone())
        .collect()
}
```

`script` takes the rules and removes the plan's before adding:

```rust
/// Returns the PowerShell script that carries out `fix`, given the firewall's
/// `rules`, which only [`Fix::ProgramRule`] reads.
///
/// The script exits with [`ACCESS_DENIED`] without administrator rights and
/// stops at the first error. A rule is added after removing any rule of the
/// same name, so running the script twice leaves one rule.
pub fn script(fix: &Fix, rules: &[Rule]) -> String {
    let name = rule_name(fix).unwrap_or_default();
    let change = match fix {
        // The game's own path differs between installs, so the rule opens the
        // port rather than naming the executable.
        Fix::GameRule => replace_rule(&name, &format!("-Protocol UDP -LocalPort {GAME_PORT}")),
        Fix::ProgramRule(program) => {
            // A rule gone since the rules were read is no error.
            let mut lines: String = program_rule_plan(rules, program)
                .iter()
                .map(|id| {
                    format!(
                        "Remove-NetFirewallRule -Name {} -ErrorAction SilentlyContinue\n",
                        quoted(id)
                    )
                })
                .collect();
            lines.push_str(&replace_rule(
                &name,
                &format!("-Program {}", quoted(&program.display().to_string())),
            ));
            lines
        }
        Fix::PrivateProfile(address) => format!(
            "$index = (Get-NetIPAddress -IPAddress {} -AddressFamily IPv4).InterfaceIndex\n\
             Set-NetConnectionProfile -InterfaceIndex $index -NetworkCategory Private\n",
            quoted(&address.to_string())
        ),
    };
    format!(
        "$ErrorActionPreference = 'Stop'\n\
         $identity = [Security.Principal.WindowsIdentity]::GetCurrent()\n\
         $principal = New-Object Security.Principal.WindowsPrincipal $identity\n\
         if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {{ exit {ACCESS_DENIED} }}\n\
         {change}"
    )
}

/// Carries out `fix`, reading the firewall's rules first for
/// [`Fix::ProgramRule`].
///
/// # Errors
///
/// Returns [`io::ErrorKind::PermissionDenied`] without administrator rights,
/// or the error PowerShell reports.
pub fn apply(fix: &Fix) -> io::Result<()> {
    let rules = match fix {
        Fix::ProgramRule(_) => netcheck::read(None)?.rules,
        Fix::GameRule | Fix::PrivateProfile(_) => Vec::new(),
    };
    powershell::run(&script(fix, &rules), &[]).map(drop)
}
```

- [ ] **Step 5: Run the tests**

Run: `cargo test --locked` (from `ds3-blaze/`)
Expected: all pass. The narrowing test in `netcheck.rs` still finds its note, now under the name `ds3-blaze: allow ds3-blaze.exe`.

- [ ] **Step 6: Commit**

```bash
git add ds3-blaze/diag ds3-blaze/cli/src/main.rs ds3-blaze/gui/src/elevate.rs ds3-blaze/gui/src/flow/step.rs
git commit -m "feat(diag): make one rule the only one of ds3-blaze's for a copy" -m "Replace Fix::ServerRule with Fix::ProgramRule, which removes the rules Windows's prompt added for any ds3-blaze executable and ds3-blaze's own rules for the program or for another folder, then adds one rule named ds3-blaze: allow <file name>. A pure function picks the rules to remove by their internal names, and the player's own rules stay."
```

---

### Task 3: Findings about the owned rules

**Files:**
- Modify: `ds3-blaze/diag/src/netcheck.rs` (`local`, `check_firewall`, `check_program`, `check_blocks`, new `check_checker_rule` and `check_ownership`, tests)

**Interfaces:**
- Consumes: Task 1's predicates and helpers; `Fix::ProgramRule`, `rule_name` (Task 2).
- Produces: findings whose texts start as below; the window and the command line read only their severity and fix.

- [ ] **Step 1: Write the failing tests**

Add helpers to `mod tests`:

```rust
    fn window() -> PathBuf {
        PathBuf::from(r"C:\Games\ds3-blaze\ds3-blaze.exe")
    }

    /// Returns a rule Windows's prompt added for `program`, as it records it.
    fn prompted(program: &Path, protocol: &str, allow: bool) -> Rule {
        let path = program.display().to_string().to_lowercase();
        Rule {
            name: "ds3-blaze".into(),
            id: format!("{protocol} Query User{{E9BAF71F-3FDD-4F15-A476-C788670C037D}}{path}"),
            ..rule(&path, protocol, allow)
        }
    }

    /// Returns the findings for `rules` on a host whose Public profile blocks
    /// inbound traffic by default.
    fn host_findings(rules: Vec<Rule>) -> Vec<Finding> {
        let mut records = records(None, vec![radmin()]);
        records.firewall = public_firewall(true);
        records.rules = rules;
        local(&records, &setup(Own::Address(OWN)))
    }

    fn finding_with<'a>(findings: &'a [Finding], text: &str) -> &'a Finding {
        findings
            .iter()
            .find(|finding| finding.text.contains(text))
            .unwrap_or_else(|| panic!("no finding with {text:?} in {findings:?}"))
    }
```

Tests:

```rust
    #[test]
    fn rules_the_prompt_added_are_replaced() {
        let findings = host_findings(vec![
            prompted(&window(), "TCP", true),
            prompted(&window(), "UDP", true),
        ]);
        let note = finding_with(&findings, r"Windows added 2 rules for C:\Games\ds3-blaze\ds3-blaze.exe");
        assert_eq!(note.severity, Severity::Note);
        assert_eq!(note.fix, Some(Fix::ProgramRule(window())));
        assert!(!findings.iter().any(|f| f.text.starts_with("no rule allows")), "{findings:?}");
    }

    #[test]
    fn a_block_rule_the_prompt_added_offers_the_fix() {
        let findings = host_findings(vec![prompted(&window(), "TCP", false)]);
        let problem = finding_with(&findings, "Windows added it when its prompt");
        assert_eq!(problem.severity, Severity::Problem);
        assert_eq!(problem.fix, Some(Fix::ProgramRule(window())));
    }

    #[test]
    fn a_block_rule_the_player_named_has_no_fix() {
        let mut block = rule(&window().display().to_string(), "TCP", false);
        block.name = "Block ds3".into();
        block.id = "{X}".into();
        let findings = host_findings(vec![block]);
        let problem = finding_with(&findings, "disable or delete it");
        assert_eq!(problem.fix, None);
    }

    #[test]
    fn an_older_rule_name_is_replaced() {
        let mut older = rule(&window().display().to_string(), "Any", true);
        older.name = "ds3-blaze: allow ds3-blaze.exe (server)".into();
        older.remote = "LocalSubnet 100.64.0.0/255.192.0.0".into();
        let findings = host_findings(vec![older]);
        let note = finding_with(&findings, "is an older rule of ds3-blaze");
        assert_eq!(note.fix, Some(Fix::ProgramRule(window())));
    }

    #[test]
    fn other_copies_rules_are_named_without_a_fix() {
        let old = PathBuf::from(r"C:\Games\ds3-blaze-0.2.0\ds3-blaze.exe");
        let mut ours_old = rule(&old.display().to_string(), "Any", true);
        ours_old.name = "ds3-blaze: allow ds3-blaze.exe (server)".into();
        ours_old.id = "{C}".into();
        let mut cli = rule(r"C:\Games\ds3-blaze\ds3-blaze-cli.exe", "Any", true);
        cli.name = "ds3-blaze: allow ds3-blaze-cli.exe".into();
        let findings = host_findings(vec![ours_old, prompted(&old, "TCP", true), cli]);
        let leftovers: Vec<&Finding> = findings
            .iter()
            .filter(|f| f.text.contains("ds3-blaze copy in"))
            .collect();
        assert_eq!(leftovers.len(), 1, "{findings:?}");
        assert!(leftovers[0].text.contains(r"C:\Games\ds3-blaze-0.2.0"), "{findings:?}");
        assert_eq!(leftovers[0].severity, Severity::Note);
        assert_eq!(leftovers[0].fix, None);
    }
```

In `a_block_rule_for_the_checking_window_is_a_problem_on_a_guest`, the part after `records.rules.clear();` becomes:

```rust
        // Without a rule naming it, Windows asks when the check starts.
        records.rules.clear();
        let findings = local(&records, &guest);
        let note = finding_with(&findings, "no rule names");
        assert_eq!(note.severity, Severity::Note);
        assert_eq!(note.fix, Some(Fix::ProgramRule(window.clone())));
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test --locked -p ds3-blaze-diag netcheck::`
Expected: the five new tests and the guest test fail; no finding with the texts asked for.

- [ ] **Step 3: Give the prompt's block rules a fix**

In `check_program`, the block branch becomes:

```rust
        if let Some(block) = covering.iter().find(|r| !r.allow) {
            let text = format!(
                "rule \"{}\" blocks inbound {protocol} to {} ({}) in the {profile} profile; ",
                block.name, program.name, program.role
            );
            findings.push(if block.owned() && block.from_prompt() {
                Finding::new(
                    Severity::Problem,
                    format!(
                        "{text}Windows added it when its prompt to let the program through was \
                         cancelled, and the fix removes it"
                    ),
                )
                .with_fix(program.fix.clone())
            } else {
                Finding::new(
                    Severity::Problem,
                    format!("{text}block rules win over allow rules, disable or delete it"),
                )
            });
        } else if let Some(allow) = covering.first() {
```

In `check_blocks`, the loop body becomes:

```rust
    for block in blocks {
        let text = format!(
            "rule \"{}\" blocks inbound UDP to {} (the direct link check) in the {} profile; ",
            block.name,
            checker.display(),
            state.name
        );
        findings.push(if block.owned() && block.from_prompt() {
            Finding::new(
                Severity::Problem,
                format!(
                    "{text}Windows added it when its prompt to let the program through was \
                     cancelled, and the fix removes it"
                ),
            )
            .with_fix(Fix::ProgramRule(checker.to_path_buf()))
        } else {
            Finding::new(
                Severity::Problem,
                format!("{text}block rules win over allow rules, disable or delete it"),
            )
        });
    }
```

- [ ] **Step 4: Offer the guest the rule**

In `check_firewall`, the call site of `check_blocks` becomes:

```rust
    if let Some(checker) = setup.checker.as_deref()
        && server != Some(checker)
    {
        check_blocks(records, state, checker, findings);
        check_checker_rule(records, state, checker, findings);
    }
```

After `check_blocks`:

```rust
/// Adds a note offering the program rule for `checker`, the executable that
/// runs the direct link check, when no rule names it in the firewall profile
/// `state` and that profile blocks inbound traffic by default.
fn check_checker_rule(
    records: &Records,
    state: &FirewallProfile,
    checker: &Path,
    findings: &mut Vec<Finding>,
) {
    // Windows asks to let a program through only when it opens a port while
    // no rule names it and the profile blocks inbound traffic.
    let named = records
        .rules
        .iter()
        .any(|rule| rule.applies_inbound(&state.name) && same_path(&rule.program, checker));
    if !state.blocks_inbound || named {
        return;
    }
    findings.push(
        Finding::new(
            Severity::Note,
            format!(
                "no rule names {} (the direct link check) in the {} profile, so Windows asks to \
                 let it through when the check starts; the fix adds a rule for the local subnet \
                 and the VPN networks",
                checker.display(),
                state.name
            ),
        )
        .with_fix(Fix::ProgramRule(checker.to_path_buf())),
    );
}
```

- [ ] **Step 5: Report the owned rules**

`local`'s docstring gains, before its last sentence: `and the rules ds3-blaze owns for the executable that runs the direct link check, or the server without one`. After the `for profile in profiles` loop in `local`:

```rust
    if let Some(home) = setup.checker.as_deref().or(setup.server.as_deref()) {
        check_ownership(records, home, &mut findings);
    }
```

After `check_checker_rule`:

```rust
/// Adds the findings about the rules ds3-blaze owns beside `home`'s own rule:
/// the allow rules Windows's prompt added for `home`, which admit any address,
/// ds3-blaze's rules for `home` under another name, and the owned rules of
/// other folders, which carry no fix of their own.
fn check_ownership(records: &Records, home: &Path, findings: &mut Vec<Finding>) {
    let fix = Fix::ProgramRule(home.to_path_buf());
    let prompted = records
        .rules
        .iter()
        .filter(|rule| rule.allow && rule.from_prompt() && same_path(&rule.program, home))
        .count();
    if prompted > 0 {
        let (rules, admit) = if prompted == 1 {
            ("a rule".to_string(), "it admits")
        } else {
            (format!("{prompted} rules"), "they admit")
        };
        findings.push(
            Finding::new(
                Severity::Note,
                format!(
                    "Windows added {rules} for {} when it asked to let it through, and {admit} any \
                     address; the fix replaces them with one rule for the local subnet and the VPN \
                     networks",
                    home.display()
                ),
            )
            .with_fix(fix.clone()),
        );
    }
    let current = rule_name(&fix);
    for older in records
        .rules
        .iter()
        .filter(|rule| rule.ours() && same_path(&rule.program, home) && Some(&rule.name) != current.as_ref())
    {
        findings.push(
            Finding::new(
                Severity::Note,
                format!(
                    "rule \"{}\" is an older rule of ds3-blaze for {}; the fix replaces it",
                    older.name,
                    home.display()
                ),
            )
            .with_fix(fix.clone()),
        );
    }
    // The folder's first spelling is shown; Windows writes the prompt's rules
    // in lower case.
    let mut folders = std::collections::BTreeMap::new();
    for rule in records
        .rules
        .iter()
        .filter(|rule| rule.owned() && !same_folder(&rule.program, home))
    {
        if let Some(folder) = Path::new(&rule.program).parent() {
            let shown = folder.display().to_string();
            folders.entry(shown.to_lowercase()).or_insert(shown);
        }
    }
    for folder in folders.into_values() {
        // A fix here would hold the setup open for an unused folder; the next
        // program rule removes these anyway.
        findings.push(Finding::new(
            Severity::Note,
            format!("rules for a ds3-blaze copy in {folder} remain; this copy's next rule change removes them"),
        ));
    }
}
```

- [ ] **Step 6: Run the tests**

Run: `cargo test --locked -p ds3-blaze-diag`
Expected: all pass.

- [ ] **Step 7: Commit**

```bash
git add ds3-blaze/diag/src/netcheck.rs
git commit -m "feat(diag): report the rules Windows's prompt added and other copies' rules" -m "Report the allow rules Windows's prompt added for this copy, which admit any address, and ds3-blaze's rules under an older name, each with the program rule as fix; give a block rule the prompt added that fix too; offer a guest the rule when nothing names the window; and name the rules of other folders in a note without a fix."
```

---

### Task 4: `fix program-rule` and `prepare`

**Files:**
- Modify: `ds3-blaze/cli/src/main.rs` (`Command`, `FixCommand`, `run_fix`, `several`, `run_several`, `fix_command_from`, `main`, tests)
- Modify: `ds3-blaze/gui/src/elevate.rs` (`fix_args`, `fixes_args`, new `prepare_args`, tests)

**Interfaces:**
- Consumes: `Fix::ProgramRule`, `fix::apply` (Task 2).
- Produces: the command line `prepare [--hosts IP] [--program-rule PATH]`; `fix program-rule [--program PATH]` (alias `server-rule`); `fix several --program-rule PATH` (alias `--server-rule`); `pub fn prepare_args(hosts: Option<Ipv4Addr>, program: Option<&Path>) -> Vec<String>` in `elevate.rs`.

- [ ] **Step 1: Write the failing tests**

In `cli/src/main.rs`'s tests:

```rust
    #[test]
    fn the_server_rule_names_still_parse() {
        let cli = Cli::try_parse_from(["ds3-blaze-cli", "fix", "server-rule"]).expect("parses");
        assert!(matches!(
            cli.command,
            Command::Fix(FixCommand::ProgramRule { program: None })
        ));
        let cli = Cli::try_parse_from(["ds3-blaze-cli", "fix", "several", "--server-rule", r"C:\x.exe"])
            .expect("parses");
        let Command::Fix(FixCommand::Several { program_rule, .. }) = cli.command else {
            panic!("not fix several");
        };
        assert_eq!(program_rule, Some(PathBuf::from(r"C:\x.exe")));
    }

    #[test]
    fn prepare_parses_both_parts() {
        let cli = Cli::try_parse_from([
            "ds3-blaze-cli",
            "prepare",
            "--hosts",
            "127.0.0.1",
            "--program-rule",
            r"C:\x.exe",
        ])
        .expect("parses");
        let Command::Prepare { hosts, program_rule } = cli.command else {
            panic!("not prepare");
        };
        assert_eq!(hosts, Some(Ipv4Addr::LOCALHOST));
        assert_eq!(program_rule, Some(PathBuf::from(r"C:\x.exe")));
    }

    #[test]
    fn prepare_fails_naming_how_many_parts_failed() {
        assert!(parts_outcome(vec![("program rule", Ok(()))]).is_ok());
        let err = parts_outcome(vec![
            ("program rule", Ok(())),
            ("hosts entry", Err(io::Error::other("denied"))),
        ])
        .expect_err("a part failed");
        assert_eq!(err.to_string(), "1 of 2 parts failed");
        assert!(prepare(None, None).is_err(), "prepare names no part");
    }
```

In `fix_commands_run_as_printed`, `fix server-rule` becomes `fix program-rule` in both expected strings. In `several_fixes_parse_in_the_order_of_the_flags`, the destructured field `server_rule` becomes `program_rule`.

In `gui/src/elevate.rs`'s tests, `several_fixes_run_as_fix_several` expects `"--program-rule"` in place of `"--server-rule"`, and:

```rust
    #[test]
    fn prepare_names_the_parts_it_is_given() {
        let program = std::path::Path::new(r"C:\My Games\ds3-blaze.exe");
        assert_eq!(
            prepare_args(Some(Ipv4Addr::LOCALHOST), Some(program)),
            ["prepare", "--hosts", "127.0.0.1", "--program-rule", r"C:\My Games\ds3-blaze.exe"]
        );
        assert_eq!(prepare_args(None, Some(program))[1], "--program-rule");
        assert_eq!(prepare_args(Some(Ipv4Addr::LOCALHOST), None), ["prepare", "--hosts", "127.0.0.1"]);
    }
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test --locked -p ds3-blaze-cli -p ds3-blaze-gui`
Expected: compile errors, `ProgramRule`, `Prepare`, `parts_outcome` and `prepare_args` not found.

- [ ] **Step 3: Rename the fix commands**

In `FixCommand`, `ServerRule` becomes:

```rust
    /// Makes this copy's Windows Firewall rule the only one of ds3-blaze's for
    /// the program: removes the rules Windows's prompt added for any ds3-blaze
    /// program and ds3-blaze's rules for other folders, then adds one admitting
    /// the local subnet and the VPN networks.
    #[command(alias = "server-rule")]
    ProgramRule {
        /// The program; the default is this executable.
        #[arg(long, value_name = "PATH")]
        program: Option<PathBuf>,
    },
```

In `Several`, `server_rule` becomes:

```rust
        /// Applies `program-rule` for the program at PATH.
        #[arg(long, value_name = "PATH", alias = "server-rule")]
        program_rule: Option<PathBuf>,
```

In `run_fix`, `FixCommand::ProgramRule { program } => Fix::ProgramRule(program.map_or_else(std::env::current_exe, Ok)?)`, and the `Several` arm passes `program_rule`. In `several`, the parameter `server_rule` becomes `program_rule` and its line `fixes.extend(program_rule.map(Fix::ProgramRule));`. In `run_several`, the message becomes `"name at least one fix: --game-rule, --program-rule or --network-profile"`. In `fix_command_from`:

```rust
        Fix::ProgramRule(program) if Some(program.as_path()) == current_exe => {
            format!("{exe} fix program-rule")
        }
        Fix::ProgramRule(program) => {
            format!("{exe} fix program-rule --program \"{}\"", program.display())
        }
```

- [ ] **Step 4: Add `prepare`**

In `Command`, after `Fix`:

```rust
    /// Prepares this PC for a host's start or a guest's connection in one run:
    /// the rule `fix program-rule` adds, then the hosts entry `hosts enable`
    /// writes; needs a console run as administrator.
    Prepare {
        /// Points the game at the server at IP, as `hosts enable --address`.
        #[arg(long, value_name = "IP")]
        hosts: Option<Ipv4Addr>,
        /// Applies `fix program-rule` for the program at PATH.
        #[arg(long, value_name = "PATH")]
        program_rule: Option<PathBuf>,
    },
```

In `main`'s match, after `Command::Fix(command) => run_fix(command),`:

```rust
        Command::Prepare {
            hosts: address,
            program_rule,
        } => prepare(address, program_rule),
```

After `run_several`:

```rust
/// Applies the program rule for `program_rule`, then points the game at
/// `address`, going on after a part that fails.
///
/// # Errors
///
/// Returns an error naming how many parts failed when any did, or when no
/// part is named.
fn prepare(address: Option<Ipv4Addr>, program_rule: Option<PathBuf>) -> io::Result<()> {
    if address.is_none() && program_rule.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "name a part: --hosts, --program-rule or both",
        ));
    }
    let mut parts = Vec::new();
    // The rule comes first, so it exists before anything opens a port.
    if let Some(program) = program_rule {
        parts.push((
            "program rule",
            fix::apply(&Fix::ProgramRule(program)).map_err(needing_administrator),
        ));
    }
    if let Some(address) = address {
        parts.push(("hosts entry", hosts(HostsCommand::Enable { address })));
    }
    parts_outcome(parts)
}

/// Prints each of `parts` with its outcome.
///
/// # Errors
///
/// Returns an error naming how many parts failed when any did.
fn parts_outcome(parts: Vec<(&str, io::Result<()>)>) -> io::Result<()> {
    let total = parts.len();
    let mut failed = 0;
    for (part, outcome) in parts {
        match outcome {
            Ok(()) => println!("{part}: done"),
            Err(err) => {
                failed += 1;
                println!("{part}: {err}");
            }
        }
    }
    if failed > 0 {
        return Err(io::Error::other(format!("{failed} of {total} parts failed")));
    }
    Ok(())
}
```

- [ ] **Step 5: Build the window's arguments**

In `gui/src/elevate.rs`, the imports gain `use std::net::Ipv4Addr;` and `use std::path::Path;` (beside `PathBuf`). `fix_args`'s arm becomes:

```rust
        Fix::ProgramRule(program) => args.extend([
            "program-rule".into(),
            "--program".into(),
            program.display().to_string(),
        ]),
```

`fixes_args`'s arm becomes `Fix::ProgramRule(program) => args.extend(["--program-rule".into(), program.display().to_string()]),`. After `hosts_args`:

```rust
/// Returns the command line's arguments for preparing this PC for a start:
/// the program rule for `program` and the hosts entry pointing the game at
/// `hosts`, each when given.
pub fn prepare_args(hosts: Option<Ipv4Addr>, program: Option<&Path>) -> Vec<String> {
    let mut args = vec!["prepare".to_string()];
    if let Some(address) = hosts {
        args.extend(["--hosts".into(), address.to_string()]);
    }
    if let Some(program) = program {
        args.extend(["--program-rule".into(), program.display().to_string()]);
    }
    args
}
```

If the compiler reports `hosts_args` as unused after Task 5, it still serves `hosts_args(None)` for restoring; leave it.

- [ ] **Step 6: Run the tests**

Run: `cargo test --locked`
Expected: all pass.

- [ ] **Step 7: Commit**

```bash
git add ds3-blaze/cli/src/main.rs ds3-blaze/gui/src/elevate.rs
git commit -m "feat(cli): add prepare and name the server rule program-rule" -m "Add prepare, which applies the program rule and then writes the hosts entry in one elevated run, going on after a part that fails. Rename fix server-rule to fix program-rule and --server-rule to --program-rule, keeping the old names as hidden aliases."
```

---

### Task 5: The host's start sets the rule

**Files:**
- Modify: `ds3-blaze/gui/src/flow/step.rs` (new `program_rule`)
- Modify: `ds3-blaze/gui/src/flow/host.rs` (`HostAction`, `Elevation`, `HostFlow`, `hosts`, `elevated`, tests)
- Modify: `ds3-blaze/gui/src/run.rs` (the host's `Prepare`)

**Interfaces:**
- Consumes: `Fix::ProgramRule`; `elevate::prepare_args` (Task 4).
- Produces: `pub fn program_rule(steps: &[Step]) -> Option<PathBuf>` in `step.rs`; `HostAction::Prepare { hosts: Option<Ipv4Addr>, program: Option<PathBuf> }` in place of `HostAction::WriteHosts`.

- [ ] **Step 1: Write the failing tests** (in `host.rs`'s `mod tests`)

```rust
    const EXE: &str = r"C:\Games\ds3-blaze\ds3-blaze.exe";

    /// Returns a network check result that offers the program rule.
    fn without_program_rule() -> HostInput {
        HostInput::Network(Ok(Network {
            local: vec![Finding {
                severity: ds3_blaze_diag::netcheck::Severity::Warning,
                text: "no rule allows inbound TCP".into(),
                fix: Some(Fix::ProgramRule(EXE.into())),
            }],
            ..Network::default()
        }))
    }

    /// Returns a flow whose start found the program rule missing and the
    /// hosts entry `state`.
    fn starting_with(state: State) -> (HostFlow, Vec<HostAction>) {
        let mut flow = flow();
        let now = Instant::now();
        flow.apply(HostInput::Click(Click::StartServer), now);
        flow.apply(without_program_rule(), now);
        let actions = flow.apply(HostInput::Hosts(Ok(state)), now);
        (flow, actions)
    }

    fn starts_the_server(actions: &[HostAction]) -> bool {
        matches!(actions, [HostAction::StartServer { .. }])
    }

    #[test]
    fn a_start_sets_the_hosts_entry_and_the_program_rule_in_one_run() {
        let now = Instant::now();
        let (mut flow, actions) = starting_with(State::EaServers);
        assert_eq!(
            actions,
            [HostAction::Prepare {
                hosts: Some(Ipv4Addr::LOCALHOST),
                program: Some(EXE.into())
            }]
        );
        assert_eq!(
            flow.apply(HostInput::Elevated(Ok(())), now),
            [HostAction::CheckNetwork { own: OWN }]
        );
        assert_eq!(
            flow.apply(HostInput::Network(Ok(Network::default())), now),
            [HostAction::ReadHosts]
        );
        let start = flow.apply(
            HostInput::Hosts(Ok(State::Redirected(Ipv4Addr::LOCALHOST))),
            now,
        );
        assert!(starts_the_server(&start), "{start:?}");
    }

    #[test]
    fn a_start_with_the_hosts_entry_in_place_asks_for_the_rule_alone() {
        let (_, actions) = starting_with(State::Redirected(Ipv4Addr::LOCALHOST));
        assert_eq!(
            actions,
            [HostAction::Prepare {
                hosts: None,
                program: Some(EXE.into())
            }]
        );
    }

    #[test]
    fn a_declined_rule_lets_the_start_go_on() {
        let now = Instant::now();
        let (mut flow, _) = starting_with(State::Redirected(Ipv4Addr::LOCALHOST));
        let declined = io::Error::new(io::ErrorKind::PermissionDenied, "declined");
        assert_eq!(
            flow.apply(HostInput::Elevated(Err(declined)), now),
            [HostAction::ReadHosts]
        );
        let start = flow.apply(
            HostInput::Hosts(Ok(State::Redirected(Ipv4Addr::LOCALHOST))),
            now,
        );
        assert!(starts_the_server(&start), "asked once: {start:?}");
    }

    #[test]
    fn a_rule_that_failed_shows_with_the_direct_link() {
        let now = Instant::now();
        let (mut flow, _) = starting_with(State::Redirected(Ipv4Addr::LOCALHOST));
        flow.apply(HostInput::Elevated(Err(io::Error::other("exit code 1"))), now);
        assert_eq!(flow.apply(without_program_rule(), now), [HostAction::ReadHosts]);
        let start = flow.apply(
            HostInput::Hosts(Ok(State::Redirected(Ipv4Addr::LOCALHOST))),
            now,
        );
        assert!(starts_the_server(&start), "{start:?}");
        assert!(says_the_fix_failed(&flow, "exit code 1"), "{:?}", flow.steps()[LINK]);
    }
```

The existing test that expects `[HostAction::WriteHosts]` now expects `[HostAction::Prepare { hosts: Some(Ipv4Addr::LOCALHOST), program: None }]`.

`step.rs` has no tests yet; add at its end:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use ds3_blaze_diag::netcheck::Severity;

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
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test --locked -p ds3-blaze-gui`
Expected: compile errors, `HostAction::Prepare` and `program_rule` not found.

- [ ] **Step 3: Add `program_rule` to `step.rs`**

After `fixes` (the module imports `std::path::PathBuf`):

```rust
/// Returns the program whose rule the steps offer to set, from the first
/// [`Fix::ProgramRule`] among [`fixes`].
pub fn program_rule(steps: &[Step]) -> Option<PathBuf> {
    fixes(steps).into_iter().find_map(|fix| match fix {
        Fix::ProgramRule(program) => Some(program),
        Fix::GameRule | Fix::PrivateProfile(_) => None,
    })
}
```

- [ ] **Step 4: Replace `WriteHosts` in `host.rs`**

`host.rs` imports `std::path::PathBuf`. In `HostAction`, `WriteHosts,` becomes:

```rust
    /// Prepares this PC in one elevated run: the program rule for `program`
    /// and the hosts entry pointing the game at `hosts`, each when given.
    Prepare {
        hosts: Option<Ipv4Addr>,
        program: Option<PathBuf>,
    },
```

In the host's `Elevation`, `Hosts` becomes `Prepare { rule: bool }` with the doc line `/// \`prepare\`, with the program rule when \`rule\` holds.`. `HostFlow` gains, after `wrote_hosts`:

```rust
    /// Whether this start asked to set the program rule.
    prepared: bool,
```

`new` sets `prepared: false`; `Click::StartServer` sets `self.prepared = false;` beside `self.wrote_hosts = false;`.

- [ ] **Step 5: Decide in `hosts`**

The first line of `hosts`, before `let step = &mut self.steps[HOSTS];` (which shadows the `step` module):

```rust
        let rule = step::program_rule(&self.steps).filter(|_| !self.prepared);
```

The `match state` becomes:

```rust
        match state {
            Ok(State::Redirected(address)) if address == Ipv4Addr::LOCALHOST && rule.is_none() => {
                // the existing body, unchanged: DONE, the details, StartServer
            }
            Ok(State::Redirected(address)) if address == Ipv4Addr::LOCALHOST => {
                self.prepare(None, rule)
            }
            _ if !self.wrote_hosts => {
                self.wrote_hosts = true;
                self.prepare(Some(Ipv4Addr::LOCALHOST), rule)
            }
            _ => {
                self.starting = false;
                step.status = Status::Failed;
                checks::show_failure(step, self.elevation_error.take(), text);
                Vec::new()
            }
        }
```

After `hosts`:

```rust
    /// Returns the elevated run that prepares this PC: the program rule for
    /// `program` and the hosts entry for `hosts`, each when given.
    fn prepare(&mut self, hosts: Option<Ipv4Addr>, program: Option<PathBuf>) -> Vec<HostAction> {
        let rule = program.is_some();
        self.prepared |= rule;
        self.elevation = Some(Elevation::Prepare { rule });
        let step = &mut self.steps[HOSTS];
        step.status = Status::Running;
        step.summary = PROMPT.into();
        vec![HostAction::Prepare { hosts, program }]
    }
```

- [ ] **Step 6: Go on after the run in `elevated`**

The `Some(Elevation::Hosts) => vec![HostAction::ReadHosts],` arm becomes:

```rust
            Some(Elevation::Prepare { rule }) if rule && !declined => {
                // The rule's outcome shows in the findings; a run that failed
                // in part shows its command beside them.
                self.fix_error = self.elevation_error.clone();
                self.check_network()
            }
            Some(Elevation::Prepare { .. }) => vec![HostAction::ReadHosts],
```

- [ ] **Step 7: Run the host's run in `run.rs`**

The `HostAction::WriteHosts => …` arm becomes:

```rust
        HostAction::Prepare { hosts, program } => HostInput::Elevated(
            elevate::run_cli(elevate::prepare_args(hosts, program.as_deref())).await,
        ),
```

- [ ] **Step 8: Run the tests**

Run: `cargo test --locked -p ds3-blaze-gui`
Expected: all pass; the guest still uses `WriteHosts` until Task 6.

- [ ] **Step 9: Commit**

```bash
git add ds3-blaze/gui/src/flow/step.rs ds3-blaze/gui/src/flow/host.rs ds3-blaze/gui/src/run.rs
git commit -m "feat(gui): set the program rule in the host's start" -m "Run prepare from the hosts step: the hosts entry and the program rule the findings offer take one administrator prompt, and a missing rule alone takes one of its own before the server starts, so Windows does not ask to let the window through. A declined rule lets the start go on, and the start asks once."
```

---

### Task 6: The guest's connection sets the rule

**Files:**
- Modify: `ds3-blaze/gui/src/flow/guest.rs` (`GuestAction`, `Elevation`, `GuestFlow`, `hosts`, `elevated`, tests)
- Modify: `ds3-blaze/gui/src/run.rs` (the guest's `Prepare`)

**Interfaces:**
- Consumes: `step::program_rule` (Task 5); `elevate::prepare_args` (Task 4).
- Produces: `GuestAction::Prepare { hosts: Option<Ipv4Addr>, program: Option<PathBuf> }` in place of `GuestAction::WriteHosts(Ipv4Addr)`.

- [ ] **Step 1: Write the failing tests** (in `guest.rs`'s `mod tests`)

```rust
    const EXE: &str = r"C:\Games\ds3-blaze\ds3-blaze.exe";

    /// Returns a network check result that offers the program rule.
    fn without_program_rule() -> GuestInput {
        GuestInput::Network(Ok(Network {
            local: vec![Finding {
                fix: Some(Fix::ProgramRule(EXE.into())),
                ..finding(Severity::Note, "no rule names the window")
            }],
            ..Network::default()
        }))
    }

    #[test]
    fn connect_sets_the_hosts_entry_and_the_program_rule_in_one_run() {
        let mut flow = flow();
        let now = Instant::now();
        flow.apply(GuestInput::Click(Click::Connect), now);
        assert_eq!(flow.apply(without_program_rule(), now), [GuestAction::ReadHosts]);
        assert_eq!(
            flow.apply(GuestInput::Hosts(Ok(State::EaServers)), now),
            [GuestAction::Prepare {
                hosts: Some(HOST),
                program: Some(EXE.into())
            }]
        );
        assert_eq!(
            flow.apply(GuestInput::Elevated(Ok(())), now),
            [GuestAction::CheckNetwork { own: OWN, peer: HOST }]
        );
        assert_eq!(
            flow.apply(GuestInput::Network(Ok(Network::default())), now),
            [GuestAction::ReadHosts]
        );
        assert_eq!(
            flow.apply(GuestInput::Hosts(Ok(State::Redirected(HOST))), now),
            [GuestAction::Reach {
                host: HOST,
                name: "Carver".into()
            }]
        );
    }

    #[test]
    fn a_declined_rule_lets_the_connection_go_on() {
        let mut flow = flow();
        let now = Instant::now();
        flow.apply(GuestInput::Click(Click::Connect), now);
        flow.apply(without_program_rule(), now);
        assert_eq!(
            flow.apply(GuestInput::Hosts(Ok(State::Redirected(HOST))), now),
            [GuestAction::Prepare {
                hosts: None,
                program: Some(EXE.into())
            }]
        );
        let declined = io::Error::new(io::ErrorKind::PermissionDenied, "declined");
        assert_eq!(
            flow.apply(GuestInput::Elevated(Err(declined)), now),
            [GuestAction::ReadHosts]
        );
        assert!(matches!(
            flow.apply(GuestInput::Hosts(Ok(State::Redirected(HOST))), now).as_slice(),
            [GuestAction::Reach { .. }]
        ));
    }
```

The existing test that expects `[GuestAction::WriteHosts(HOST)]` now expects `[GuestAction::Prepare { hosts: Some(HOST), program: None }]`.

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test --locked -p ds3-blaze-gui guest`
Expected: compile errors, `GuestAction::Prepare` not found.

- [ ] **Step 3: Replace `WriteHosts` in `guest.rs`**

`guest.rs` imports `std::path::PathBuf`. In `GuestAction`, `WriteHosts(Ipv4Addr),` becomes:

```rust
    /// Prepares this PC in one elevated run: the program rule for `program`
    /// and the hosts entry pointing the game at `hosts`, each when given.
    Prepare {
        hosts: Option<Ipv4Addr>,
        program: Option<PathBuf>,
    },
```

In the guest's `Elevation`, `Hosts` becomes `Prepare { rule: bool }` with the doc line `/// \`prepare\`, with the program rule when \`rule\` holds.`. `GuestFlow` gains, after `wrote_hosts`:

```rust
    /// Whether this connection asked to set the program rule.
    prepared: bool,
```

`new` sets `prepared: false`; `Click::Connect` sets `self.prepared = false;` beside `self.wrote_hosts = false;`.

- [ ] **Step 4: Decide in `hosts`**

The first line of `hosts`, before `let step = &mut self.steps[HOSTS];`:

```rust
        let rule = step::program_rule(&self.steps).filter(|_| !self.prepared);
```

The `match state` becomes:

```rust
        match state {
            Ok(State::Redirected(address)) if address == self.host && rule.is_none() => {
                // the existing body, unchanged: DONE, the details, Reach
            }
            Ok(State::Redirected(address)) if address == self.host => self.prepare(None, rule),
            _ if !self.wrote_hosts => {
                self.wrote_hosts = true;
                self.prepare(Some(self.host), rule)
            }
            _ => {
                step.status = Status::Failed;
                checks::show_failure(step, self.elevation_error.take(), text);
                Vec::new()
            }
        }
```

After `hosts`:

```rust
    /// Returns the elevated run that prepares this PC: the program rule for
    /// `program` and the hosts entry for `hosts`, each when given.
    fn prepare(&mut self, hosts: Option<Ipv4Addr>, program: Option<PathBuf>) -> Vec<GuestAction> {
        let rule = program.is_some();
        self.prepared |= rule;
        self.elevation = Some(Elevation::Prepare { rule });
        let step = &mut self.steps[HOSTS];
        step.status = Status::Running;
        step.summary = PROMPT.into();
        vec![GuestAction::Prepare { hosts, program }]
    }
```

- [ ] **Step 5: Go on after the run in `elevated`**

The `Some(Elevation::Hosts) => vec![GuestAction::ReadHosts],` arm becomes:

```rust
            Some(Elevation::Prepare { rule }) if rule && !declined => {
                // The rule's outcome shows in the findings; a run that failed
                // in part shows its command beside them.
                self.fix_error = self.elevation_error.clone();
                self.check_network()
            }
            Some(Elevation::Prepare { .. }) => vec![GuestAction::ReadHosts],
```

- [ ] **Step 6: Run the guest's run in `run.rs`**

The `GuestAction::WriteHosts(address) => …` arm becomes:

```rust
        GuestAction::Prepare { hosts, program } => GuestInput::Elevated(
            elevate::run_cli(elevate::prepare_args(hosts, program.as_deref())).await,
        ),
```

- [ ] **Step 7: Run every check**

Run (from `ds3-blaze/`): `cargo fmt --check`, `cargo clippy --locked --all-targets --all-features -- -D warnings`, `cargo test --locked`
Expected: clean, all pass.

- [ ] **Step 8: Commit**

```bash
git add ds3-blaze/gui/src/flow/guest.rs ds3-blaze/gui/src/run.rs
git commit -m "feat(gui): set the program rule in the guest's connection" -m "Run prepare from the guest's hosts step as the host's start does, so the window's rule exists before the direct link check opens the game's port and Windows does not ask."
```

---

### Task 7: Documents

**Files:**
- Modify: `docs/design/gui.md`, `docs/guides/network-checks.md`, `docs/nexus/description.bbcode.txt`, `docs/README.md`
- Delete: `docs/design/firewall-rules.md`

- [ ] **Step 1: `gui.md`, Network findings and fixes**

After the paragraph that starts "`Fix` names an action the window offers as a button", add:

```markdown
The rules for ds3-blaze's executables follow one model: one rule per copy, named by `fix::rule_name`, admitting `netcheck::admitted_remote`. `Fix::ProgramRule` makes it so, and `fix::program_rule_plan` picks what it removes: the rules Windows's prompt added (`Rule::from_prompt`, by their internal name) and ds3-blaze's own rules for the program or for another folder. A rule the player named stays. The check reports the prompt's rules, older names and other folders' rules (`check_ownership` in `netcheck.rs`); other folders' rules carry no fix of their own, so an unused folder neither holds the setup open nor asks for administrator rights, and the next program rule removes them.
```

- [ ] **Step 2: `gui.md`, Elevation**

After the paragraph about a run that exits with a code other than 0, add:

```markdown
Start and Connect run the command line's `prepare`: the program rule when the findings offer it, and the hosts entry when it is missing, in one prompt, before the server or the exchange opens a port, so Windows does not ask to let the window through. With the hosts entry in place, a missing rule alone takes a prompt of its own; declining it lets the start go on, and Windows asks instead. `prepared` in each flow keeps a start from asking twice.
```

In the paragraph that starts "Windows asks whether to let a program through the firewall when the program opens a port", the first sentence becomes "Windows still asks whether to let a program through when it opens a port while no rule names it, as after a declined prompt: the host's server as it starts, either window's exchange as it binds `GAME_PORT`."

- [ ] **Step 3: `network-checks.md`**

In the **This PC** list, after the bullet about the Windows Firewall rules, add:

```markdown
- the rules Windows added when it asked to let a ds3-blaze program through, which admit any address, and ds3-blaze's rules under an older name, as notes whose fix replaces them; the rules of ds3-blaze copies in other folders, as a note that the next program rule removes them.
```

In the paragraph that starts "A blocking firewall rule is a problem", after its second sentence add: "A block rule Windows added when its prompt was cancelled carries the program rule as its fix."

The Fixes table becomes:

```markdown
| Command | Change |
|---|---|
| `fix game-rule` | allows inbound UDP on the game's port from the networks below, for any program, since ds3-blaze does not know where the game is installed |
| `fix program-rule [--program PATH]` | makes this copy's rule the only one of ds3-blaze's for the program: removes the rules Windows's prompt added for any ds3-blaze program and ds3-blaze's rules for other folders, then allows inbound traffic from the networks below to the program, the running `ds3-blaze-cli.exe` by default |
| `fix network-profile --address IP` | sets the network of the adapter holding the address to Private |
| `fix several [--game-rule] [--program-rule PATH] [--network-profile IP]` | applies the fixes named, one after another, so a single prompt covers them; a failed fix does not stop the others |
| `prepare [--hosts IP] [--program-rule PATH]` | the program rule, then the hosts entry `hosts enable` writes, in one run; the window runs it at Start and Connect |
```

After the paragraph about the rules' names, add: "Deleting a copy's folder leaves its rule until another copy starts; `Remove-NetFirewallRule -DisplayName 'ds3-blaze: allow ds3-blaze.exe'` removes it at once."

- [ ] **Step 4: Nexus page**

In Troubleshooting, the bullet `[*]If Windows asks whether to let [i]ds3-blaze.exe[/i] through the firewall, allow it.[/*]` becomes:

```text
[*]The window adds its own firewall rule when it starts. If Windows still asks whether to let [i]ds3-blaze.exe[/i] through, for instance after you declined the window's permission prompt, allow it.[/*]
```

- [ ] **Step 5: Remove the design file**

```bash
git rm docs/design/firewall-rules.md
```

and delete its row from the Design table in `docs/README.md`.

- [ ] **Step 6: Check for the old names**

Run: `git grep -n -e "server-rule" -e "ServerRule" -- . ":!docs/plans"`
Expected: only the `alias` lines in `cli/src/main.rs` and the alias test.

- [ ] **Step 7: Commit**

```bash
git add docs
git commit -m "docs: describe the window's own firewall rule" -m "Record in the spec and the guide that the window keeps one firewall rule per copy and adds it in Start's and Connect's prepare, the program-rule fix and the prepare command, and tell players on the Nexus page that Windows asks only after a declined prompt."
```

---

### Task 8: Verification and merge

- [ ] **Step 1: Every check**

Run (from `ds3-blaze/`): `cargo fmt --check`, `cargo clippy --locked --all-targets --all-features -- -D warnings`, `cargo test --locked`; from the repository: `powershell -NoProfile -ExecutionPolicy Bypass -File tools/notices.ps1 -Check`
Expected: clean, all pass, notices current.

- [ ] **Step 2: Read the rules without rights**

Run: `cargo run -q --locked -p ds3-blaze-cli -- net-check --peer 26.0.0.1`
Expected: on the maintainer's PC, notes about the rules of the `ds3-blaze-0.2.0-windows-x64` and `ds3-blaze-0.3.0-windows-x64` folders in `dist`; the run changes nothing.

- [ ] **Step 3: By hand, with the release build** (it changes the firewall; ask the maintainer before each run)

Build with `powershell -ExecutionPolicy Bypass -File .\tools\package.ps1` and unpack into a new folder, then:

1. Host a game, Start: one administrator prompt, and Windows does not ask.
2. `(New-Object -ComObject HNetCfg.FwPolicy2).Rules | Where-Object { $_.ApplicationName -like '*ds3-blaze*' } | Select-Object Name, ApplicationName, RemoteAddresses` lists one `ds3-blaze: allow ds3-blaze.exe` for the new folder with `LocalSubnet` and the VPN networks, and no rule of another folder or of the prompt.
3. Stop hosting, Start again: no prompt about the rule.
4. Remove the rule, set the hosts entry (`ds3-blaze-cli.exe hosts enable` as administrator), Start, decline the prompt: the start goes on, Windows asks, and after the window has the focus again its findings show the answer.

- [ ] **Step 4: Merge**

```bash
git switch main
git merge --no-ff feat/firewall-rules -m "Merge branch 'feat/firewall-rules'"
```

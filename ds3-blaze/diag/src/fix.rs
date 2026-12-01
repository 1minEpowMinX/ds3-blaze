//! Changes to the Windows network settings that resolve a finding of the
//! network check; each needs administrator rights.

use crate::netcheck::{self, Fix, OWN_PREFIX, Rule, admitted_remote, same_folder, same_path};
use crate::p2p::GAME_PORT;
use crate::powershell::{self, ACCESS_DENIED};
use std::io;
use std::path::Path;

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

/// Returns the lines that replace the inbound allow rule `name` with one
/// limited by `filter`, in every firewall profile, admitting the addresses
/// [`admitted_remote`] names only.
fn replace_rule(name: &str, filter: &str) -> String {
    let name = quoted(name);
    let remote = admitted_remote();
    format!(
        "Remove-NetFirewallRule -DisplayName {name} -ErrorAction SilentlyContinue\n\
         New-NetFirewallRule -DisplayName {name} -Direction Inbound -Action Allow -Profile Any -RemoteAddress {remote} {filter} | Out-Null\n"
    )
}

/// Returns `text` as a single-quoted PowerShell string.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::netcheck::Rule;
    use std::net::Ipv4Addr;
    use std::path::{Path, PathBuf};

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
    fn rule_names_share_one_pattern() {
        assert_eq!(
            rule_name(&Fix::GameRule),
            Some(format!("ds3-blaze: allow UDP {GAME_PORT} (game P2P)"))
        );
        assert_eq!(
            rule_name(&Fix::ProgramRule(PathBuf::from(r"C:\Games\ds3-blaze.exe"))),
            Some("ds3-blaze: allow ds3-blaze.exe".into())
        );
        assert_eq!(rule_name(&Fix::PrivateProfile(Ipv4Addr::LOCALHOST)), None);
    }

    #[test]
    fn program_rule_plan_keeps_one_copy_and_the_players_rules() {
        let program = Path::new(r"D:\Games\ds3-blaze-0.3.0\ds3-blaze.exe");
        let rules = [
            owned_rule(
                r"d:\games\ds3-blaze-0.3.0\ds3-blaze.exe",
                "ds3-blaze",
                "TCP Query User{A}",
                true,
            ),
            owned_rule(
                r"d:\games\ds3-blaze-0.3.0\ds3-blaze.exe",
                "ds3-blaze",
                "UDP Query User{B}",
                false,
            ),
            owned_rule(
                r"D:\Games\ds3-blaze-0.2.0\ds3-blaze.exe",
                "ds3-blaze: allow ds3-blaze.exe (server)",
                "{C}",
                true,
            ),
            owned_rule(
                r"d:\games\ds3-blaze-0.2.0\ds3-blaze.exe",
                "ds3-blaze",
                "TCP Query User{D}",
                true,
            ),
            owned_rule(
                r"D:\Games\ds3-blaze-0.3.0\ds3-blaze.exe",
                "ds3-blaze: allow ds3-blaze.exe (server)",
                "{E}",
                true,
            ),
            owned_rule(
                r"D:\Games\ds3-blaze-0.3.0\ds3-blaze-cli.exe",
                "ds3-blaze: allow ds3-blaze-cli.exe",
                "{F}",
                true,
            ),
            owned_rule(
                r"D:\Games\ds3-blaze-0.3.0\ds3-blaze.exe",
                "My ds3 rule",
                "{G}",
                false,
            ),
            owned_rule(r"C:\Steam\deadspace3.exe", "Dead Space 3", "{H}", true),
        ];
        assert_eq!(
            program_rule_plan(&rules, program),
            [
                "TCP Query User{A}",
                "UDP Query User{B}",
                "{C}",
                "TCP Query User{D}",
                "{E}"
            ]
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

    #[test]
    fn game_rule_opens_the_game_port() {
        let script = script(&Fix::GameRule, &[]);
        let name = rule_name(&Fix::GameRule).expect("a rule");
        assert!(script.contains(&format!("Remove-NetFirewallRule -DisplayName '{name}'")));
        assert!(script.contains(&format!("New-NetFirewallRule -DisplayName '{name}'")));
        assert!(script.contains(&format!("-Protocol UDP -LocalPort {GAME_PORT}")));
        assert!(script.contains("-Direction Inbound -Action Allow -Profile Any"));
    }

    #[test]
    fn every_rule_admits_the_local_subnet_and_the_vpn_networks_only() {
        for fix in [
            Fix::GameRule,
            Fix::ProgramRule(PathBuf::from(r"C:\Games\ds3-blaze.exe")),
        ] {
            let script = script(&fix, &[]);
            assert!(
                script.contains("-RemoteAddress LocalSubnet,100.64.0.0/10 "),
                "{script}"
            );
        }
    }

    #[test]
    fn private_profile_changes_the_adapter_holding_the_address() {
        let script = script(&Fix::PrivateProfile(Ipv4Addr::new(26, 0, 0, 1)), &[]);
        assert!(script.contains("Get-NetIPAddress -IPAddress '26.0.0.1' -AddressFamily IPv4"));
        assert!(script.contains("-NetworkCategory Private"));
    }

    #[test]
    fn every_script_stops_without_administrator_rights() {
        for fix in [
            Fix::GameRule,
            Fix::ProgramRule(PathBuf::from("ds3-blaze.exe")),
            Fix::PrivateProfile(Ipv4Addr::LOCALHOST),
        ] {
            let script = script(&fix, &[]);
            assert!(script.starts_with("$ErrorActionPreference = 'Stop'\n"));
            assert!(script.contains(&format!("{{ exit {ACCESS_DENIED} }}")));
        }
    }
}

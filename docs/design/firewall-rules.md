# Firewall rules for ds3-blaze's programs

The window keeps one inbound Windows Firewall rule per copy of itself and adds it before anything opens a port. This document records why, and how it tells its rules from the ones Windows and the player add. The code holds the rules themselves; where a section names a function or a constant, that is the source of truth. [2026-12-01-firewall-rules.md](../plans/2026-12-01-firewall-rules.md) lists the tasks that built it, and [network-checks.md](../guides/network-checks.md) lists the findings and the commands.

## Why one rule per copy

Windows adds rules of its own for a program that opens a port while no rule names it, after asking the player whether to let it through. They differ from the rules `fix` adds:

| | The rule `fix` adds | The rules Windows adds |
|---|---|---|
| Display name | `Fix::rule_name` | the file's description, `ds3-blaze` |
| Internal name | a GUID | `TCP Query User{GUID}<path>`, `UDP Query User{GUID}<path>` |
| Remote addresses | `netcheck::admitted_remote` | any |
| Profiles | all | the ones ticked in the prompt |
| Prompt cancelled | | block rules, which win over every allow rule |

Left alone, those rules undo the narrowing to `admitted_remote` at the first start from a new folder; each unpacked copy collects its own pair, which outlives the folder; and a cancelled prompt leaves block rules that stop the direct link check. So the window adds its own rule before the server or the exchange opens a port, which leaves Windows nothing to ask, and replaces whatever the prompt added earlier.

## The rule

For the running copy's executable the window keeps one rule: the name `Fix::rule_name` gives it, the program's full path, any protocol, every profile, remote addresses `admitted_remote`. It serves the host's server and the direct link check on both sides. The game rule (`Fix::GameRule`) names no program, so it is not tied to a copy and stays as it is.

## Owned rules

A rule is ds3-blaze's to remove when `Rule::owned` holds: its program is a ds3-blaze executable (`netcheck::is_ds3_blaze_exe`), and either its display name starts with `OWN_PREFIX` (`Rule::ours`) or its internal name starts with one of `PROMPT_IDS` (`Rule::from_prompt`). The internal name identifies the prompt's rules, allow or block, whatever the program's description or the system language; the display name does not. Every other rule stays: one the player named, the game installer's rule for `deadspace3.exe`, any other program's.

A copy is a folder. Rules for executables in the running copy's folder are the copy's own; rules for executables in any other folder are leftovers. Paths compare without regard to case (`same_path`, `same_folder`), since Windows writes the prompt's rules in lower case.

`fix::program_rule_plan` picks what `Fix::ProgramRule` removes: the prompt's rules for any folder, and ds3-blaze's own rules for another folder or for the program itself under any name, older names included. ds3-blaze's rule for the other executable in the same folder stays, since `ds3-blaze-cli.exe fix program-rule` adds it for `serve`.

Rules are removed rather than disabled: Windows does not ask about a program that has a disabled rule, and that rule lets nothing through.

The selection is a pure function in Rust, and the PowerShell that `fix::script` writes only removes each rule it names by its internal name and adds the one rule, so the selection has unit tests without a firewall.

## Reading the rules

The last field of `netcheck::SCRIPT`'s `RULE` record is the rule's internal name, `Get-NetFirewallRule`'s `Name`. The prompt's rules name a program, so they arrive through the `Get-NetFirewallApplicationFilter` branch, which works without administrator rights; the COM branch, which reads the game port's rules, leaves the field empty.

The findings come from `check_program`, `check_blocks`, `check_checker_rule` and `check_ownership` in `netcheck.rs`. Two choices among them are deliberate:

- A block rule the prompt added carries the program rule as its fix, since ds3-blaze owns it. A block rule the player named carries none: it is the player's to disable or delete.
- Leftovers of another folder are a note with no fix. A note that offers a fix counts as an issue (`checks::add_findings`), so an old folder alone would keep the setup card open and ask for administrator rights. The next program rule removes them instead.

## Start and Connect

Start and Connect run the command line's `prepare`, which takes the hosts entry and the program rule in one administrator prompt. It applies the rule first, so the rule exists before anything opens a port. A failed part does not stop the other, and the run fails when either did (`parts_outcome`). It takes no other fix: the game rule and the network category stay with "Fix it", since a changed network category is something the player should choose.

`hosts()` in each flow builds the run after the network check: the hosts entry when it is missing, and the rule when the steps offer `Fix::ProgramRule` (`step::program_rule`) and this start has not asked yet. `Elevation::prepared` records that it asked, so a start asks once. After a run with the rule the network is checked again and the start goes on through the hosts step; after a run without it the hosts state is read again.

A declined prompt fails the hosts step only when the entry was still to be written. When only the rule was declined the start goes on, Windows asks on its own, and the focus refresh reads the answer. A run that failed in part shows its command in the hosts step when the entry is missing, and otherwise in the direct link row through `Elevation::fix_error`, beside the finding and its button.

Stop hosting and Disconnect leave the rule: it admits only `admitted_remote`, and the copy's next start then needs no prompt for it. A copy's rule outlives its folder until another copy changes its own; [network-checks.md](../guides/network-checks.md) gives the line that removes it by hand.

The optional Steam SDR tunnel (`ds3-blaze-cli.exe tun-bridge`) adds no firewall rule of its own and does not change the Wintun adapter's network category silently: its `/30` subnet is on-link (`LocalSubnet`), so the existing rules cover it, and switching the adapter to Private stays with "Fix it".

## Command line

`fix program-rule` and `fix several --program-rule` carry the rule's fix; `server-rule` and `--server-rule`, their names in 0.2.0, stay as hidden `clap` aliases so scripts written for it keep working. `prepare` is what the window runs at Start and Connect.

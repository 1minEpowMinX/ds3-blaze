# Firewall rules for the window

Status: design, not built. Once built, its substance moves into [gui.md](gui.md) and [network-checks.md](../guides/network-checks.md), and this file shrinks to what they do not hold.

## Problem

Two sets of inbound Windows Firewall rules exist for the same `ds3-blaze.exe`, and neither knows the other.

| | The rule `fix` adds | The rules Windows adds |
|---|---|---|
| When | the player presses "Fix it" | the program opens a port while no rule names it, and Windows asks whether to let it through |
| Display name | `fix::rule_name`, which names the file only | the file's description, `ds3-blaze` |
| Internal name | a GUID | `TCP Query User{GUID}<path>`, `UDP Query User{GUID}<path>` |
| Remote addresses | `netcheck::admitted_remote` | any |
| Profiles | all | the ones ticked in the prompt |
| Prompt cancelled | | block rules, which win over every allow rule |

What follows from that:

- The rules Windows adds admit any address, so the narrowing to `admitted_remote` holds only until the first start from a new folder. The network check counts those rules as allowing and reports nothing.
- Each unpacked copy collects its own pair of rules, and they stay after the folder is gone.
- The `fix` rule's display name carries no path, so fixing one copy replaces another copy's rule.
- A cancelled prompt leaves block rules that the check reports as a problem, with no button to remove them.
- The window checks the rules before the server or the exchange opens a port, which is when Windows asks; the focus refresh in `HostFlow::refresh` and `GuestFlow::refresh` catches the answer only afterwards.

## Goals

1. No rule for a ds3-blaze executable admits more than `admitted_remote`.
2. Windows does not ask: the window's rule exists before the server or the exchange opens a port.
3. Rules of other copies are removed.
4. A block rule left by a cancelled prompt is removed by a button.

## Rules and ownership

**One rule per copy.** For the executable of the running copy, the window keeps exactly one rule: display name `ds3-blaze: allow <file name>`, the program's full path, any protocol, every profile, remote addresses `admitted_remote`. It serves the host's server and the direct link check of both sides. The game rule (`Fix::GameRule`) is not tied to a copy and does not change.

**Owned rules.** An inbound rule whose program's file name matches `ds3-blaze*.exe` is ds3-blaze's to remove when either holds:

- its display name starts with `ds3-blaze: `, which covers the rules `fix` adds, including the older ones named `… (server)`;
- its internal name matches `^(TCP|UDP) Query User\{`, which Windows gives every rule its prompt adds, allow or block, whatever the description or the system language.

Every other rule is left alone: one the player named, the game installer's rule for `deadspace3.exe`, any other program's.

**A copy** is a folder. Rules for executables in the running copy's folder are the copy's own; rules for executables in any other folder are leftovers. Paths compare without regard to case, since Windows writes the prompt's rules in lower case.

**`Fix::ProgramRule(path)`** replaces `Fix::ServerRule(path)` and does, in one run:

1. remove every owned rule that Windows's prompt added, for any folder;
2. remove every owned `ds3-blaze: ` rule whose program lies in another folder than `path`;
3. replace the `ds3-blaze: ` rule for `path` itself, whatever its older name.

Owned `ds3-blaze: ` rules for the other executable in the same folder stay: `ds3-blaze-cli.exe fix program-rule` adds them for `serve`.

Rules are removed rather than disabled: Windows does not ask about a program that has a disabled rule, and that rule lets nothing through.

## Detection

**Reading.** The `RULE` record of `netcheck::SCRIPT` gains an eleventh field, the rule's internal name (`Get-NetFirewallRule`'s `Name`). The rules Windows's prompt adds name a program, so they arrive through the `Get-NetFirewallApplicationFilter` branch, which works without administrator rights; the COM branch, which reads the game port's rules, leaves the field empty. `Rule` gains the field and two predicates, `from_prompt` and `ours`.

**Findings**, about the executable the check is given as `Setup::server` and `Setup::checker`:

| Found | Severity | Fix | Asked for at Start or Connect |
|---|---|---|---|
| No `ds3-blaze: ` rule for this executable | warning on the host's PC, as now; note on the guest's | `ProgramRule` | yes |
| An allow rule Windows's prompt added for this executable | note: added by Windows, admits any address, the fix replaces it | `ProgramRule` | yes |
| A block rule Windows's prompt added for this executable | problem, as now, the fix removes it | `ProgramRule` | yes |
| A block rule the player named | problem, as now: disable or delete it | none | |
| A `ds3-blaze: ` rule that admits any address or leaves out a network | note, as now | `ProgramRule` | yes |
| Owned rules of another folder | note naming the folder: removed with this copy's next rule change | none | |

Leftovers carry no fix of their own, so an old folder alone neither keeps the setup card open (a note that offers a fix counts as an issue, `checks::add_findings`) nor asks for administrator rights. `ProgramRule` removes them whenever it runs, and Start or Connect runs it in every session that writes the hosts file.

## Command line

- **`fix program-rule [--program PATH]`** replaces `fix server-rule`, with the running executable as the default program.
- **`fix several … [--program-rule PATH]`** replaces `--server-rule PATH`.
- `server-rule` and `--server-rule` stay as hidden `clap` aliases, so scripts and texts written for 0.2.0 keep working.
- **`prepare [--hosts IP] [--program-rule PATH]`** is new: what Start or Connect needs, in one elevated run. It applies the program rule first, so the rule exists before anything opens a port, then the hosts entry. A failed part does not stop the other; each part prints a line, and the exit code is not 0 when one failed. Without administrator rights it exits with `powershell::ACCESS_DENIED`, as `fix` does. It takes no other fix: the game rule and the network category stay with "Fix it", since a changed network category is something the player should choose.

**Selection in Rust.** `fix program-rule` reads the rules with `netcheck::read`, and a pure function, `fix::program_rule_plan(records, path)`, returns the internal names to remove and the rule to add. PowerShell only runs `Remove-NetFirewallRule -Name` for each name and `New-NetFirewallRule` once, so the selection is tested without a firewall.

`elevate::prepare_args(hosts, program)` builds the window's arguments, beside `hosts_args` and `fixes_args`.

## Start and Connect

`hosts()` in each flow decides, after the network check, from two facts: whether the steps offer a `Fix::ProgramRule(path)`, whose path the flow takes from the fix, and whether this start already asked, kept in a new flag `prepared` beside `wrote_hosts`.

| hosts state | Rule needed, not asked yet | Action |
|---|---|---|
| points where it should | no | go on: `StartServer`, or `Reach` |
| points where it should | yes | `prepare --program-rule PATH` |
| does not, not written yet | no | `prepare --hosts IP` |
| does not, not written yet | yes | `prepare --hosts IP --program-rule PATH` |
| does not, written already | | the hosts step fails, as now |

IP is 127.0.0.1 for the host and the host's address for the guest. `Elevation::Hosts` becomes `Elevation::Prepare { rule }`.

After the run:

- With the rule in it, the network is checked again (`Purpose::Steps`), and the chain goes on through the hosts step to the start; `prepared` keeps the start from asking twice.
- Without it, the hosts state is read again, as now.
- A declined prompt fails the hosts step when the entry was still to be written, as now. When only the rule was declined, the start goes on, Windows asks on its own, and the focus refresh reads the answer.
- A run that failed in part shows its command to repeat (`elevate::Failure`) in the hosts step when the entry is missing, and otherwise in the direct link row through `fix_error`, beside the finding and "Fix it".

While the prompt is awaited, the hosts row says `guest::PROMPT`, for a run with the rule alone too: it is all preparing the PC for the start.

Stop hosting and Disconnect leave the rule: it admits only `admitted_remote`, and the copy's next start then needs no prompt for it. A copy's rules outlive its folder until another copy starts; [network-checks.md](../guides/network-checks.md) gives the `Remove-NetFirewallRule` line for a player who only deletes the folder.

## Tests

- `netcheck`: the eleventh field; `from_prompt` and `ours`; one test per row of the findings table, among them a block rule the player named staying without a button and the rules of `ds3-blaze-cli.exe` in the same folder not counting as leftovers.
- `fix`: `program_rule_plan` over a mix of owned and other rules, allow and block, the same folder and another, a path in other case, a rule the player named; the rule's name; the script's text.
- Command line: parsing `prepare`; the `server-rule` and `--server-rule` aliases; a non-zero exit code when one part of `prepare` fails.
- Window: each row of the Start and Connect table, for the host and the guest; a declined rule with the hosts entry written; `prepared` asking once; where a partial failure shows; `prepare_args`.

By hand, since it changes the firewall:

1. Unpack into a new folder, press Start: one administrator prompt, and Windows does not ask.
2. The firewall lists one `ds3-blaze: allow ds3-blaze.exe` with `admitted_remote`, and no rule of another folder or of the prompt.
3. A second Start of the same copy asks for nothing about the rule.
4. Declining the prompt with the hosts entry written: the start goes on, Windows asks, and after the window regains the focus it shows the outcome.

## Documents

In the same commits as the code: [gui.md](gui.md) (Elevation, Network findings and fixes, Order of the steps), [network-checks.md](../guides/network-checks.md) (the Fixes table, the new findings, removing the rules after deleting a folder), the Nexus page's Troubleshooting (the window adds its own rule; allow Windows's prompt if it still appears), and the README where it names the command.

## Release

Part of 0.3.0, which is tagged after this is built: without it, the narrowing of `security(diag): limit firewall fixes to the local subnet` lapses at the first prompt.

# Documentation

Subject: Dead Space 3 for PC (Steam version, launched through the EA App). Analysis started on 2026-11-24.

## Research

What the game and EA's servers do, as observed.

| File | Contents |
|---|---|
| [game.md](research/game.md) | What the exe reveals: BlazeSDK version, trusted SSL roots, the P2P network stack, code encryption |
| [captures.md](research/captures.md) | Traffic captures against EA's servers: login, QoS, the player's NAT, demangler, UDP between players |
| [protocol.md](research/protocol.md) | What the game requires from a Blaze server, stage by stage: redirector, login, host's room, second player |

## Design

How ds3-blaze answers that research, and in what stages.

| File | Contents |
|---|---|
| [architecture.md](design/architecture.md) | Layout with the emulator and a VPN, existing work, sources |
| [plan.md](design/plan.md) | Work stages and their status, risks and open questions |
| [gui.md](design/gui.md) | The players' window, the workspace and the command line: what each part is for and why it works that way |
| [firewall-rules.md](design/firewall-rules.md) | The window's one firewall rule per copy: why it replaces the rules Windows's prompt adds, and which rules it removes |

## Plans

| File | Contents |
|---|---|
| [2026-11-26-gui.md](plans/2026-11-26-gui.md) | Stages that carry out [gui.md](design/gui.md), with step-by-step tasks for the next one |
| [2026-12-01-firewall-rules.md](plans/2026-12-01-firewall-rules.md) | Built: the tasks that gave each copy of the window one firewall rule, replacing the rules Windows's prompt adds |

## Guides

| File | Contents |
|---|---|
| [network-checks.md](guides/network-checks.md) | The window's network and server checks run by hand from the command line, for when the window is not enough |

## Images

| File | Contents |
|---|---|
| [how-it-works.svg](images/how-it-works.svg) | Official co-op compared with ds3-blaze, shown at the top of the README and used for the Nexus gallery |

## Publishing

| File | Contents |
|---|---|
| [nexus/](nexus/description.bbcode.txt) | Text of the Nexus Mods page, in BBCode. Its "Installation", "Playing" and "Going back to EA's servers" repeat "Getting started" in the top-level README, since the page has to stand on its own, so a change to those sentences goes into both. It names no command, option or port: the window owns the procedure |
| [nexus/changelog.txt](nexus/changelog.txt) | Changelog of the Nexus Mods page, newest version first: the version, a line of dashes, then one change per line, ending with a link to the GitHub release that lists every commit |

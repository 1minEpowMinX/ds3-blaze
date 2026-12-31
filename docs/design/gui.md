# The window, the workspace and the command line

The players' window, `ds3-blaze.exe`, does what the command line asks of a player by hand: finding their own VPN address, editing the hosts file as administrator, starting the direct link check on both PCs at once and restoring the EA servers afterwards. The command line, `ds3-blaze-cli.exe`, does the same one command at a time, for tests and troubleshooting. Both share one core.

This document records what each part is for and why it works the way it does. The code holds the values, texts and rules themselves; where a section names a function or a constant, that is the source of truth. [plan.md](plan.md) lists the stages that built the window.

## Workspace

`ds3-blaze/` is a Cargo workspace:

| Folder | Crate | Holds |
|---|---|---|
| `core/` | `ds3-blaze-core` | the server, its events and state, the player book, the hosts file, the VPN adapters |
| `diag/` | `ds3-blaze-diag` | the network findings and their fixes, the P2P exchange, `reach`; the protocol test in `diag/tests/protocol` |
| `steam/` | `ds3-blaze-steam` | optional Valve Steam Datagram Relay (SDR) + Wintun point-to-point tunnel (`flow`, `steam_api`, `tunnel`, `wintun`) |
| `cli/` | `ds3-blaze-cli` | `ds3-blaze-cli.exe`: argument parsing with `clap` derive and console output; `proxy` and `ea-check` behind the feature `research` |
| `gui/` | `ds3-blaze-gui` | `ds3-blaze.exe`: the window, built with `eframe` |

The players' executable is the window, so it carries the name players know, `ds3-blaze.exe`. A release build of the window has no console (`windows_subsystem = "windows"` in `gui/src/main.rs`), which is why the command line is a separate executable rather than a mode of the same one.

## Core

### Server lifecycle

`Server::start(config)` binds the redirector, Blaze and QoS listeners and returns a `ServerHandle`; `ServerHandle::stop` or dropping the handle stops all three. The window binds them to the address the host chose (`Config::bind`), so the server cannot be reached through this PC's other networks. The redirector then listens on 127.0.0.1 as well, for the host's own game, whose hosts entry names that address. The handle gives the event stream, a state snapshot and the player book. The configuration carries every port, so a test starts a server on free ports inside its own process; the default ports are the constants in `core/src/server.rs`.

### State and events

The window renders from `ServerHandle::snapshot()`: the sessions with address, name and login state, the refused addresses, and the rooms with their state, members and checkpoint. The snapshot is the source of truth for what the window shows, so a missed event never leaves the window wrong.

`Event` (`core/src/event.rs`) goes out on one `tokio::sync::broadcast` channel per process, like the log file. Log lines and notices that state changed make the window repaint; the command line subscribes to the same channel and prints the log lines. `log!` writes the session file under `logs/`, and the core never prints to stdout.

### Player book

`PlayerBook` holds a `Roster` behind a `RwLock`: the names by address, the names guests sent, the allowed addresses and the "only allowed players" switch. Renaming a player or letting in a refused address takes effect for the next connection without restarting the server. The switch starts on unless the network check found a VPN adapter holding the host's address, because the firewall rules admit everyone on a physical network's subnet. A guest whose `reach` finds Blaze hanging up is told to have the host press Let in. `PlayerBook::admits` decides admission and `Roster::name_for` the name a player gets (see "Guest nickname").

### hosts

The `hosts` module owns a section of the hosts file between `BEGIN_LINE` and `END_LINE` (`core/src/hosts.rs`). It refuses a section without its end line, removes lines ending in `LEGACY_MARKER`, keeps the file's own encoding and line endings, writes the backup `hosts.ds3-blaze.bak` without any ds3-blaze entries, and flushes the DNS cache afterwards.

The text transformation is a pure function, `rewrite(file, action)`, which takes the file's bytes and returns the updated file and the backup, so it is tested without touching the system file. Reading the state (`EaServers`, `Redirected(address)`, `Broken`) needs no rights; writing needs an elevated process.

Windows uses the first entry it finds for a name. An entry for a redirected name outside the section, written by hand or by another program, therefore wins over the section when it comes before it, and takes the game elsewhere. The state reports such an entry and its line, so the window and `hosts status` can say which line to remove. The module never removes it, since it is not ds3-blaze's.

### VPN adapters

`vpn::choices` lists the IPv4 adapters through `GetAdaptersAddresses`, VPN adapters first, with the detection `netcheck` also uses (`is_vpn`). The start screen shows the list at once, without the few seconds a PowerShell call takes.

## Diagnostics

### Network findings and fixes

`netcheck` returns findings (`Finding` in `diag/src/netcheck.rs`), each with a severity, a sentence and an optional fix. It has two parts. The local part needs no peer and runs on the host's PC and the guest's alike: the VPN adapter, other VPN adapters that are up, the network profile, the firewall rules for the game and for ds3-blaze. The route part checks the route to a given peer. Both work on parsed records, apart from the PowerShell call that reads them, so their rules have unit tests without the machine's network state. [network-checks.md](../guides/network-checks.md) lists what each part reports.

The route part compares the route with the adapter that holds the player's own VPN address, the one chosen on the start screen, rather than with any adapter whose name looks like a VPN. Another tunnel that takes over the peer's addresses is then caught whatever its adapter is called. Other VPN adapters that are up, which the local part already notes, are named again only when the route fails, as a possible cause. On the command line the own address is optional; without it, any adapter `is_vpn` recognises counts as the player's.

The route part sees only routing. A VPN client that drops traffic with filters while the routes stay intact (a kill switch) shows only in the exchange, so a `p2p` run that gets no answer while another VPN adapter is up names that adapter as a possible cause.

Every text about another VPN adapter is conditional ("while its VPN is connected"), because many VPN clients keep their adapter up, with its address, while disconnected. Windows reports the adapter, not the tunnel, so the window cannot tell whether that VPN is on.

`Fix` names an action the window offers as a button, carrying what the action needs. The firewall rules are named by `Fix::rule_name` after one pattern, and a fix replaces a rule of its own name, so running it twice leaves one rule. The command line's `fix` command carries each one out, and the window starts that command elevated. After a fix the window runs the local part again, and the new findings show whether it worked. A failed run counts too, since `fix several` may have applied some of its fixes before one failed.

The rules for ds3-blaze's executables follow one model, one rule per copy, which `Fix::ProgramRule` sets. [firewall-rules.md](firewall-rules.md) records why, and how the window tells its rules from the ones Windows's prompt and the player add.

### P2P check

`p2p` is the exchange `p2p-check` runs: both sides ping each other's address on `GAME_PORT` and answer the other's pings, as the game does. Both players run the same exchange; the windows add only the guest's request for it, `qos::LINK_PATH`.

The two runs start at the same moment without the players arranging it, because the guest is the signal:

- The guest's window asks the host's server for the check (`qos::LINK_PATH`), then starts the exchange with the host. It does so when `reach` passes and on each "Check again".
- The host's window starts it with an address the first time a Blaze connection arrives from that address (`Event::Connection`), which is the guest's `reach` a moment earlier. Refused connections count too, so the check runs while the host decides whether to let the guest in. Later connections start nothing, since the game connects again and again while it holds the port.
- The host's window also starts it on the guest's request (`Event::LinkCheck`) unless a run is going on, which covers every run after the first. The server sends the event only for addresses the player book admits.

Each run lasts at most `p2p::DEFAULT_SECONDS`, and the row counts it down. Neither window starts it again by itself; the guest's "Check again" runs it on both PCs, and the host's runs it on the host's alone.

The exchange binds `GAME_PORT`, which the game holds while it runs. A failed bind is reported as "close the game to run the check", which the bind error itself gives, so the window needs no knowledge of the game's process.

### Server reachability

`reach` is the guest's check of the host's server. It resolves `gosredirector.ea.com`, which confirms that the hosts entry is in effect, and compares the result with the expected address; asks the redirector for the server instance over SSLv3; sends one `preAuth` to the Blaze server; and queries QoS over HTTP and UDP. It creates no room and starts no matchmaking, so it is safe against a host who is already playing.

The redirector has to hand out the address being checked: a server advertising another address sends the guest's game elsewhere, so that fails the redirector stage, and `preAuth` is then not tried. The other stages connect to the checked address directly and run whatever the name resolves to. Each stage has a timeout of its own (`reach::STAGE_TIMEOUT`), so a packet dropped over the VPN costs seconds rather than the TCP connect timeout.

The expected address and the server's address are separate parameters (`reach --host IP [--expect IP]`, where `--expect` defaults to `--host`). The guest expects the host's address and checks the host's server. The host expects 127.0.0.1 and checks its own server through its VPN address, which shows that the listeners answer on the VPN interface. Given the player's name, `reach` also sends it to the host's server as a last stage (see "Guest nickname").

### Protocol test

The protocol test in `diag/tests/protocol` runs the game's client sequence (login, room creation, the second client's join, matchmaking timeout, QoS) against a server it starts with `Server::start` on free ports. It runs inside the test process only. Against a live host its matchmaking would join the host's real public room, and its two logins would break invite matching, which works only while exactly two players are logged in.

## Window

### Start screen

The start screen holds an optional **Steam Tunnel (Valve SDR)** card at the top, followed by the player's name and address on the VPN or the LAN in one card and the two modes as large cards below it: host a game, or join a friend.

The Steam card stays idle at startup so VPN and LAN players never touch Steam. Clicking **Connect to Steam** dynamically loads `steam_api64.dll` (beside the executable) on a dedicated unelevated worker thread (`ds3-blaze-steam`). Both the host and the guest pick one specific Steam friend from a modal friend list (keeping the mode cards visible); the host admits only that SteamID. The worker starts `ds3-blaze-cli.exe tun-bridge` elevated through `gui/src/elevate.rs` to create the temporary Wintun adapter (`172.31.233.1/30` or `172.31.233.2/30`, MTU 1200) and forwards only validated peer-to-own IPv4 packets between the localhost UDP bridge and Valve SDR. The decisions live in the pure state machine `ds3_blaze_steam::flow::TunnelFlow`. When the adapter comes up, the start screen refreshes adapters and selects the tunnel endpoint without overwriting the guest's saved VPN host address.

The player's own address is chosen here once, for both modes. Players on one router without a VPN play over their network adapter's address, so the window's texts say "the VPN or the LAN" wherever they name the network. The address chosen last, kept in the settings, is taken again while an adapter holds it, and the first address `vpn::choices` returns otherwise, so going back from a mode or opening the window again keeps a Wi-Fi address the player preferred to a VPN's. It is shown as one line with its adapter's name and "Change", which opens the list of VPN adapters and of the adapter holding the chosen address, with the others behind "Show all adapters". Without an adapter to choose, the line asks the player to connect the VPN or the network and offers "Read adapters again". When another VPN adapter is up beside the chosen one, a line under the address says that this VPN, while connected, can take over the other player's traffic.

A name the rule refuses says why under the name field, and the cards stay disabled. Each card is one button, for the keyboard and screen readers as well as the mouse. When the hosts file holds ds3-blaze entries while no server or connection is active, as after a crash, a notice offers "Restore EA servers"; otherwise the screen says nothing about the hosts file.

A line at the foot of the window gives the version and the short hash of the commit the build comes from, with a link to the repository the workspace manifest names. The hash is dimmer than the version, shows the full hash and the commit date on hover, and copies the full hash on a click. `gui/build.rs` sets all three and leaves them empty outside a git checkout, where the line gives the version alone.

### Mode screen

A mode's screen holds, from top to bottom:

- **Header:** Back as an arrow, and "Hosting" or "Joining" with the host's address ("Joining a friend" before one is typed).
- **Banner:** one sentence on where things stand, an optional second line, one main button and a tone (neutral, success, warning, failure). A spinner takes the button's place while a step runs.
- **Setup:** the steps as quiet rows.
- **Session**, host only: the room, the players and the server log.
- **Footer:** the button that undoes the mode's changes, "Stop hosting" or "Disconnect".

Back is disabled, with its reason on hover, while a step runs and until the footer's button has undone what the mode changed (the server running or the hosts file touched). The window therefore never leaves a mode whose state it would no longer show. The window title is "ds3-blaze"; the player's name shows on the start screen and in the host's session only.

Once the mode is set up (`setup_done` in each flow), the setup rows collapse into one line, "Setup done", which the player may open. When a step runs, needs a fix or fails, the list opens by itself. What the player opened belongs to that mode's screen: starting, connecting and stopping close every row and the line again, and the other mode starts with all of them closed.

Once Stop hosting or Disconnect has restored the EA servers, every step waits again as before the first start. A restore that fails keeps what the run found, since the game still goes to ds3-blaze.

### Look

Every screen is one column of cards, centred in the window and no wider than `theme::COLUMN`, on a background darker than the cards. A title in small capitals opens each part: Setup, This game, Players, Server log on a mode's screen; You and Play on the start screen. The setup rows, the players and the room's three values each sit in one card with thin lines between their parts, and an open row's details, the log and the fields sit in wells darker than the card.

Colour carries one meaning each. The accent fills the banner's button, the one thing to press next, marks the shield and a running step, and colours the bar of a neutral banner; nothing else uses it. Green, orange and red mark how a step, a finding or a player stands, and tint the banner with its bar on the left. A done row is plain text and a waiting one weak, so the eye goes to the banner first and then to whatever needs attention. The palette, the type sizes and the spacing are defined once, in `gui/src/ui/theme.rs`.

### Banner

The banner is a pure function of a mode's state (`GuestFlow::banner`, `HostFlow::banner`): it reads the steps, whether the server runs and whether a step is busy, and stores nothing, so it never disagrees with the rows. Its rules are checked in order and the first that matches wins, which puts a cause before its effect: a firewall fix waits until the host's server answers.

"Fix it" applies every fix the findings offer in one elevated run of `fix several`, so the player sees one administrator prompt. It runs the local part first and applies only the fixes the fresh findings still offer, with no prompt when none remain, since the rules may have changed after the findings were read (`checks::Purpose::Fix`). A finding's own fix button does the same for its fix.

Windows still asks whether to let a program through when it opens a port while no rule names it, as after a declined prompt: the host's server as it starts, either window's exchange as it binds `GAME_PORT`. The answer adds an allow or a block rule after the local part read the rules. So when the window regains the focus after a port opened, or while a fix is offered, it reads the local part again (`HostFlow::refresh`, `GuestFlow::refresh`), no sooner than `REFRESH_INTERVAL` in `app.rs` after the last such check. That check only redraws the findings; the guest's steps after the network do not follow it, since the game may hold its port by then.

The banner's button is the only place "Connect", "Start server" and "Fix it" appear; the rows do not repeat it.

### Step rows

A row is a sign (waiting, running, done, needs a fix, failed), one sentence in the player's words and, when it has details, a chevron. A waiting row says what the step will do; a done row says what is now true. Clicking a row opens its panel: the technical lines (the hosts entry, the listeners, the `reach` stages, the exchange counters), the findings with one button per fix, and the step's buttons such as "Check again". Rows stay as the player left them, apart from the setup list opening by itself. The direct link's row takes the findings of the network check before its own check only when one of them is an issue, so a row that has not run shows no results. An issue is a warning, a problem or a note that offers a fix (`checks::add_findings`), so the setup list, which folds over a waiting row without issues, never hides a fix.

The host's steps are Network, Game, Server and Direct link, the last named after the guest once known. The guest's steps are Network, Game, Host's server, Direct link and Start Dead Space 3. Their sentences are `WAITING` and `DONE` in `gui/src/flow/host.rs` and `guest.rs`.

A mode is a list of steps. Each step owns its state, its sentence and its panel; the rendering only reads them, so the step logic has unit tests without a window.

The crate keeps the two apart by folder. `gui/src/flow` holds the modes' state machines and everything the window shows of them (the banner, the steps, the session, the start screen's form, the closing dialog's state) and never names egui; a test fails if one of its modules does. `gui/src/ui` draws what a flow holds and returns the clicks, changing nothing but the fields it binds, among them which rows are open. `app.rs` carries the clicks to the flows and the flows' actions to the background work in `run.rs`, and owns the I/O: the hosts file, the adapters, the server, the elevated runs; a test fails if a flow module reads or changes the machine itself.

A debug build fills the screens with made-up states when the variable `preview::VARIABLE` names one of the states `gui/src/preview.rs` defines, so each banner and the session can be looked at without a VPN, an administrator prompt or a second PC.

### Order of the steps

The guest's "Connect" runs the route part before the hosts file changes. A route problem stops the steps after it, since the hosts entry, `reach` and the exchange would all go through the same wrong route; the banner says what to change, and "Connect" runs it again. The host learns the guest's address only from the guest's first connection, so the host's route part runs alongside the exchange that connection starts, and the exchange still begins when the guest's does.

The direct link is checked before either player starts the game, because the check needs `GAME_PORT`. While it runs, the guest's banner says not to start the game until the countdown ends, and the host's room tile says the same until the check with the guest has finished.

When the host's game is already running as the guest connects, the host's run cannot bind the port and the guest's pings go unanswered. The guest's banner then says that a host whose game is running closes it, and the guest presses "Check again".

The window does not block the game from starting during a check. A passing run ends `LINGER` after both directions work, so the window is a few seconds. The ways to block a launch (an `Image File Execution Options` debugger entry, or ending the game's process) need administrator rights, look like malware to antivirus software, and leave the game unable to start if the window crashes. How the game behaves when it starts while a check holds `GAME_PORT` has not been observed; a check in game would decide whether the banner's warning needs to be stronger.

### Host session

| Part | Shows |
|---|---|
| Room | the room's state and how many of its places are taken; before a room exists, "Start Dead Space 3 and create a game"; while the check with the guest runs, to wait before starting the game |
| Progress | the level and restore point `GAME_CHECKPOINT` stands at, under their names in the game's level list; the checkpoint's two numbers when the list does not name it |
| Matchmaking | whether the room is open to matchmaking |
| Players | the host's own row; each connected guest with its name and address, Rename opening a field in the name's place, an emptied name returning to the guest's own, and beside a name the host set the guest's own nickname with "Use this name"; each refused address as someone turned away, with the nickname it sent and "Let in"; the switch "Only let in players I approve" |
| Log | the last `SESSION_LOG_LINES` lines, "Open logs folder" |

A refused address has no name to change; Rename comes once it is let in.

The two numbers of `GAME_CHECKPOINT` are the game's internal ones and match no chapter the game shows, so the Progress tile names the checkpoint instead. The names come from the level list in the host's installed game (`core/src/levels.rs`, see "Progress" in [protocol.md](../research/protocol.md)), read as the host's screen opens, so the repository carries no copy of the game's data. The names are the technical ones of the game's files, with spaces for underscores so a long one wraps between words. Without an installed game that the registry names, the tile shows the numbers and the session log says why.

### Elevation

Writing the hosts file and applying fixes need administrator rights. The window itself runs without them, so the server never runs elevated. The window starts `ds3-blaze-cli.exe` next to itself through `ShellExecuteExW` with the verb `runas` (one UAC prompt per action), waits for it, and then checks the outcome by reading the state again: the hosts state needs no rights, and the network findings come from the local check.

A run that exits with a code other than 0 has failed, and the step that started it says so. The elevated run is hidden and its error output goes nowhere, so the step shows the PowerShell command that repeats the run, with the command line's full path and a button that copies it (`step::Failure`). Run by hand in a PowerShell started as administrator, the command prints the reason. A declined prompt changes nothing and checks nothing again.

Start and Connect run the command line's `prepare`: the program rule when the findings offer it, and the hosts entry when it is missing, in one prompt, before the server or the exchange opens a port, so Windows does not ask to let the window through. With the hosts entry in place, a missing rule alone takes a prompt of its own; declining it lets the start go on, and Windows asks instead. `Elevation` in `gui/src/flow/elevation.rs`, which both modes share, keeps a start from asking twice; [firewall-rules.md](firewall-rules.md) gives the rest.

A button that starts such a run carries a shield before its label and the hover text "Windows asks for permission". The flow that builds the button marks it (`Button::elevated`), and `row::action`, the one function that draws a `Button`, draws the shield. The main button sets the shield on a dark disc, since the glyph's own blue is lost on the accent. A disabled button gives the reason on hover (`Button::disabled_by`).

### Settings

`ds3-blaze.toml` next to the executable keeps the player's name, the last mode, this PC's last address, the last host address and the names the host gave known players. The archive is meant to be unpacked into a folder of its own, where the logs already go. The settings file does not affect the command line, which stays predictable for tests.

### Closing

Closing the window while the hosts file points at ds3-blaze asks whether to restore the EA servers, with restoring as the default.

## Command line

`ds3-blaze-cli` uses `clap` derive, so `ds3-blaze-cli --help` and the option errors come from the code. It runs the server (`serve`), sets and removes the hosts entry (`hosts`), applies the network fixes the window offers (`fix`), prepares this PC for a start in one run (`prepare`: the program rule, then the hosts entry), and runs the checks (`net-check`, `p2p-check`, `reach`) that [network-checks.md](../guides/network-checks.md) describes. `fix`, `prepare` and the commands that change the hosts file need an elevated console. `proxy` and `ea-check` exist only in a build with the feature `research`.

## Documentation roles

The window owns the procedure: its banner and step rows say what to do and how to fix what is wrong. The documents do not retell it.

| Document | Holds | Leaves out |
|---|---|---|
| Nexus page | what the mod is and why, requirements, a short start ("run `ds3-blaze.exe`, choose a mode, follow the steps"), going back to EA, limitations, log privacy | commands, options, ports |
| README | the same short start, the command line with a pointer to `ds3-blaze-cli --help`, the login token warning, development | the option list, which `clap` generates |
| [network-checks.md](../guides/network-checks.md) | manual checks with the command line for when the window is not enough | |

The README and the Nexus page share the few sentences of the short start, because the Nexus page has to stand on its own; [docs/README.md](../README.md) notes that a change to them goes into both.

## Guest nickname

The guest's window sends the player's name to the host's server, so the host does not type it, and the guest's window shows the name the host's game will use.

**Rule.** `players::check_nickname` holds the rule, modelled on EA persona names: a length within `players::NICKNAME_LENGTH`, and ASCII letters, digits, `-` and `_` only. The start screen's name field, `serve --name` and `--player`, and the server's handling of a sent name all apply it, so a name needs no escaping in a URL, a log line or the settings file.

**Request.** `GET` on `qos::NICKNAME_PATH` with the name in `qos::NICKNAME_PARAM`, on the QoS HTTP listener. The server takes the guest's address from the connection, so a guest can name only itself. It answers 200 with the name its game will show for that address, or 400 with the reason when the rule refuses the name. A server without nicknames answers the path with its usual 404.

**Precedence.** `Roster::name_for` puts the names the host set above the names guests sent (`offered`). A name the host set therefore wins without a confirmation step, and clearing it in the session brings the guest's name back. A sent name is kept for a refused address too, so the host sees whom "Let in" admits. `offered` lives as long as the server: the settings file keeps only the host's names, and a guest sends its name at each connection, so a nickname changed since the last session is not overruled by an old copy.

**Timing.** A player already logged in keeps the name it logged in with, so the name has to arrive before the guest's game logs in. In the guest's steps it does, since `reach` comes before the step that starts the game.

**Guest side.** `reach` runs the nickname stage (`Stage::Nickname`) last when it is given a name, and `reach --name NICK` does so on the command line. `nickname_reply`, a pure function, reads the answer against the name that was sent: the same name passes as "the host sees you as …"; another name passes as "the host calls you …", since the game works under it and the host can change it; 404 fails as a host whose ds3-blaze takes no nicknames; 400 fails with the server's reason. The window shows a failed nickname stage as a warning, not a failure: the game still works under the name the host's server gives, and the direct link step does not wait for it.

**Saves.** Campaign progress lives in local saves only, and neither player's save holds a player name, the id `Player::from_name` derives or an EA account id. This was checked on 2026-11-26 on the host's and the guest's saves from the co-op of 2026-11-25, and again on 2026-11-29 on both players' saves after a restore point reached together between two PCs. A nickname may therefore change between sessions without a warning.

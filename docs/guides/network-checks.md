# Network checks from the command line

The window runs these checks itself, in its Network, Host's server and Direct link steps, and shows their lines in each step's details. The commands below run them by hand, for when the window is not enough: comparing the two PCs' results line by line, checking a host that runs `serve`, or repeating one check without the others. None of them needs the game. `ds3-blaze-cli.exe <command> --help` lists each command's options.

## `net-check`

```powershell
.\ds3-blaze-cli.exe net-check --peer <other PC's VPN address> --address <this PC's VPN address>
```

The command reads the Windows settings through PowerShell (NetTCPIP, NetAdapter, NetSecurity and the Windows Firewall COM API), without administrator rights, and prints its findings in two parts, each line marked `[ok]`, `[note]`, `[warning]` or `[problem]`. It fails when a finding is a problem.

`--address` names this PC's VPN address. Without it, any adapter whose name looks like a VPN client's counts as this PC's; with it, only the adapter holding that address does, so another VPN that takes over the other player's address is caught whatever its adapter is called. Players on a LAN without a VPN give it, since no adapter of theirs looks like a VPN client's.

**This PC:**

- the adapter holding this PC's VPN address is up;
- other VPN adapters that are up, as a note: another VPN client can take over or drop the traffic;
- the category of this PC's network ("Public" or "Private") and whether the firewall is on in its profile;
- third-party firewalls, which are only named, since their rules are not visible to Windows;
- the Windows Firewall rules for the game (rules for `deadspace3.exe`, or rules that open the game's UDP port to any program) and for the server, taken to be the `ds3-blaze-cli.exe` that runs the check. A host who serves from the window needs the rule for `ds3-blaze.exe` instead, which the window's own check looks for. Only the host's PC needs the server's rule; a guest can leave a warning about it. A `ds3-blaze: allow …` rule that admits any remote address, or leaves out one of the networks a fix admits, is a note whose fix recreates it.
- the rules Windows added when it asked to let a ds3-blaze program through, which admit any address, and ds3-blaze's rules under an older name, as notes whose fix replaces them; the rules of ds3-blaze copies in other folders, as a note that the next program rule removes them.

A profile set to "Blocks all incoming connections" in Windows Security ignores every allow rule, which is a problem. Only a VPN adapter is offered the Private category, since a physical network classified as Public may be shared with strangers. On the host's PC such a network is a warning, because the fixed rules admit everyone on the local subnet; the host plays there only with people they trust, or over a VPN.

A blocking firewall rule is a problem, since it takes precedence over allowing ones. So is a rule blocking UDP to the program that runs the direct link check: `ds3-blaze-cli.exe` here, `ds3-blaze.exe` in the window. Windows adds one when its "Allow access" prompt for that program is cancelled, and such a rule carries the program rule as its fix. The check needs no allowing rule of its own, since it sends from the port it listens on and the firewall lets the answers in. A missing allowing rule is a warning only where the profile blocks inbound traffic by default.

**Route to the other player:**

- Windows has a route to the other player's address;
- it leaves through this PC's VPN adapter, and the address lies in that adapter's network, with no gateway in between;
- a UDP socket sending to the other player picks this PC's VPN address as its source.

When the route fails while another VPN adapter is up, that adapter is named as a possible cause. Many VPN clients keep their adapter up while disconnected, so the findings about another adapter hold only while its VPN is connected.

## Fixes

A finding that a Windows setting can resolve is followed by a `fix:` line with the command that changes it. Each runs in a PowerShell started as administrator:

| Command | Change |
|---|---|
| `fix game-rule` | allows inbound UDP on the game's port from the networks below, for any program, since ds3-blaze does not know where the game is installed |
| `fix program-rule [--program PATH]` | makes this copy's rule the only one of ds3-blaze's for the program: removes the rules Windows's prompt added for any ds3-blaze program and ds3-blaze's rules for other folders, then allows inbound traffic from the networks below to the program, the running `ds3-blaze-cli.exe` by default |
| `fix network-profile --address IP` | sets the network of the adapter holding the address to Private |
| `fix several [--game-rule] [--program-rule PATH] [--network-profile IP]` | applies the fixes named, one after another, so a single prompt covers them; a failed fix does not stop the others |
| `prepare [--hosts IP] [--program-rule PATH]` | the program rule, then the hosts entry `hosts enable` writes, in one run; the window runs it at Start and Connect |

The firewall rules are named `ds3-blaze: allow …`, so they sort together in the Windows Firewall list. Both admit only Windows Firewall's `LocalSubnet` (the networks of this PC's own addresses) and the VPN networks it leaves out, listed in `VPN_NETWORKS` in [netcheck.rs](../../ds3-blaze/diag/src/netcheck.rs). Tailscale is one: its adapter holds the address under a /32 mask, so its `LocalSubnet` is this PC alone. Running a fix again replaces its rule rather than adding a second one. `Remove-NetFirewallRule -DisplayName '<name>'` removes a rule that is no longer wanted. Running `net-check` again shows whether the fix worked.

Deleting a copy's folder leaves its rule until another copy starts; `Remove-NetFirewallRule -DisplayName 'ds3-blaze: allow ds3-blaze.exe'` removes it at once.

## `p2p-check`

```powershell
.\ds3-blaze-cli.exe p2p-check --peer <other PC's VPN address> --address <this PC's VPN address>
```

Start it on both PCs at the same time. It runs `net-check` first, then each side sends UDP pings to the game's port from the same port, as the game does, and answers the other side's pings. The result shows in which direction packets do not arrive. When no answers come back while another VPN adapter is up, the result names that adapter: a VPN client's kill switch drops traffic without changing the routes, so only the exchange shows it.

The game holds its port while it runs, so the check needs the game closed.

## `reach`

The guest runs it while the host's server is running:

```powershell
.\ds3-blaze-cli.exe reach --host <host's VPN address>
```

It goes through every connection the game makes before it joins, one line per stage:

1. **hosts entry**: `gosredirector.ea.com` resolves to the host's address. When it does not, the line is followed by the `hosts enable` command that sets the entry.
2. **redirector**: the host's redirector answers over SSLv3 and sends the game to the host's address. A server that sends it elsewhere was started with another `--advertise` address.
3. **Blaze server**: the server the redirector names answers `preAuth`. It is not tried when the redirector stage fails. A server that hangs up without answering is read as one that has not approved this PC: the host lets it in with **Let in** in the window, or with `--player` when `serve` runs with `--only-listed`.
4. **QoS HTTP** and **QoS UDP**: the host's QoS services answer.
5. **nickname**, only with `--name NICK`: the host's server takes the name, and the line says which name the host sees, since a name the host set wins over the one sent.

The check creates no room and starts no matchmaking, so it is safe while the host is already playing.

The host can check its own server through the VPN, which shows that the listeners answer on the VPN interface:

```powershell
.\ds3-blaze-cli.exe reach --host <host's own VPN address> --expect 127.0.0.1
```

When the host's own check passes but the guest's stages give no answer, the host's firewall drops the guest's connections; `net-check` on the host's PC names the missing rule.

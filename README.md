# Dead Space 3 co-op without EA servers

`ds3-blaze` is a local Blaze server for Dead Space 3 co-op on PC. It stands in for the EA servers that bring players together: the redirector, login, game rooms, matchmaking and QoS. Game traffic flows directly between the players over Radmin VPN (or any other VPN that puts them on one subnet) or over a local network they share, so the ISP's NAT no longer gets in the way.

Each player needs their own copy of Dead Space 3, bought on Steam or in the EA App. The game is still launched through the EA App, which checks that copy; the server replaces Blaze only and does not check ownership itself. Copies that bypass the EA App are not supported.

![Official co-op fails when one player is behind a strict NAT; with ds3-blaze both players share the built-in Steam SDR tunnel or a VPN, the server runs on the host's PC, and game traffic flows directly between them](docs/images/how-it-works.svg)

## Status

| Part               | Status                                                                                    |
| ------------------ | ----------------------------------------------------------------------------------------- |
| Redirector (SSLv3) | works in game                                                                             |
| Online login       | works in game                                                                             |
| Host's room        | works in game: create, play, quit with a save                                             |
| Second player      | works in game through Quick Match and through an EA App invite                            |
| Window             | both modes tested between two PCs over Radmin VPN, up to a restore point reached together |

Protocol analysis, traffic captures and the work plan: [docs/](docs/README.md).

## Getting started

Both players extract the [release archive](#release-archive) into an empty folder of its own, outside the game folder: the window keeps its settings and logs there. Back up your saves before the first session.

1. Both join the same VPN network, or the same local network, and keep the game closed.
2. Both open `ds3-blaze.exe`, type the name to play under and check the address it picked.
3. The host chooses **Host a game**, the guest **Join a friend** with the host's address. The banner at the top of the window says what to do next and offers a button for it; Windows asks for permission before the window changes the hosts file or a network setting.
4. When the guest's banner says **Ready**, both start the game and go online in co-op. A public game lets the guest in through Quick Match; a private one takes invites only, so the host invites the guest through the EA App.

**Stop hosting** or **Disconnect** points the game back at the EA servers, and closing the window offers the same. If the PC went down while the game still pointed at ds3-blaze, open the window again: the start screen offers **Restore EA servers**. Delete the folder only after that, since until then the game on that PC reaches only the ds3-blaze server, not EA's.

## Steam Tunnel (Valve SDR)

If both players have Steam accounts and are friends on Steam, you can skip Radmin VPN / Hamachi / Tailscale and use the optional **Steam Tunnel (Valve SDR)** card on the start screen:

1. The release archive already includes the unmodified `wintun.dll` from [wintun.net](https://www.wintun.net/) (under Wintun's Prebuilt Binaries License; see `THIRD_PARTY_NOTICES`). Place `steam_api64.dll` beside `ds3-blaze.exe` — ideally from Valve's [Steamworks SDK](https://partner.steamgames.com/doc/sdk), or from another source (such as a 64-bit Steam game or [Steamworks.NET](https://github.com/rlabrecque/Steamworks.NET/releases)) as long as it is signed by Valve: open the file's **Properties → Digital Signatures** and verify the signer is **`Valve Corp.`**. It is not bundled in the repository because it is proprietary to Valve.
2. Click **Connect to Steam** in the Steam Tunnel card (Steamworks is not initialized until you click it).
3. The host clicks **Host via Steam (`172.31.233.1`)**, picks the friend to admit from the Steam friends list, approves the temporary Wintun adapter prompt, and then clicks **Host a game**.
4. The guest clicks **Join friend via Steam (`172.31.233.2`)**, picks the host from the Steam friends list (or enters their SteamID64), and then clicks **Join a friend** (`172.31.233.1` is pre-filled without overwriting your saved VPN address).

The tunnel uses a private `/30` subnet (`172.31.233.0/30`, MTU 1200) over Valve's Steam Datagram Relay, admits only the selected Steam friend, validates packet headers in both directions, and removes the temporary Wintun adapter when stopped or when the window closes. You can verify the setup from the command line with `ds3-blaze-cli.exe steam-check`.

## Release archive

Release archives are on the repository's Releases page. Each holds the window (`ds3-blaze.exe`), the command line (`ds3-blaze-cli.exe`), `wintun.dll`, this README, the license and the third-party notices.

GitHub Actions builds every release archive and signs a build provenance attestation for it and for both executables inside. With the [GitHub CLI](https://cli.github.com/) installed, either file can be checked against this repository's release workflow; the command fails for a file that workflow did not produce:

```powershell
gh attestation verify <archive or executable> --repo 1minEpowMinX/ds3-blaze --signer-workflow 1minEpowMinX/ds3-blaze/.github/workflows/release.yml
```

To build from source instead, install stable Rust on Windows and run `tools\package.ps1`. It builds the release binaries and writes the same archive to `dist\`.

```powershell
powershell -ExecutionPolicy Bypass -File .\tools\package.ps1
```

## Command line

`ds3-blaze-cli.exe` does what the window does, one command at a time: it runs the server, sets and removes the hosts entry, checks the network and applies its fixes, and checks the host's server from the guest's PC. It is for tests, scripts and the cases the window does not cover. `--help` lists its commands and options:

```powershell
.\ds3-blaze-cli.exe --help
.\ds3-blaze-cli.exe <command> --help
```

[docs/guides/network-checks.md](docs/guides/network-checks.md) describes the network checks and when to run them by hand.

Without the window, remove the hosts entry from a PowerShell started as administrator:

```powershell
.\ds3-blaze-cli.exe hosts disable
```

`hosts status` shows which servers the game reaches and needs no administrator rights. Each change to the hosts file first saves it as it was, minus any ds3-blaze entries, to `hosts.ds3-blaze.bak` beside it; restoring that copy also returns to the EA servers.

## Logs and privacy

The server writes its logs to `logs\` in the folder it runs from. It leaves out the names and EA ids of the player's EA App friends and the identifiers of the PC and the router, but the logs still hold the players' nicknames and IP addresses, so share them only privately. Logs written by versions up to 0.3.0 also hold the friend lists and hardware identifiers.

[`tools/anonymize-log.ps1`](tools/anonymize-log.ps1) writes a copy of a log, or of every log in a folder, as `<name>.anonymized.log` with those fields hidden and every address outside the local network replaced by a label such as `<ip1>`. It works on logs of every version:

```powershell
powershell -ExecutionPolicy Bypass -File .\anonymize-log.ps1 .\logs
```

Logs of the `proxy` command also contain EA account data and the persona name; the script refuses them, and they must not be published. `.gitignore` keeps logs, traffic captures, memory dumps and game files out of the repository.

When a player logs in, the game sends the server the EA login token it got from the EA App. `ds3-blaze` ignores the token and leaves it out of the logs, but it still reaches the host's PC in plain text, and while it is valid it can sign in to EA as that player. Encryption cannot prevent this, since the host's PC is the recipient. Join only a host you trust.

## Development

Each feature or fix is developed on its own branch named `<type>/<name>`, where `<type>` is one of the commit types below, and lands on `main` through a merge (`git merge --no-ff`); nothing is committed to `main` directly.

CI on GitHub Actions checks every push to any branch and every pull request into `main`. [`.github/workflows/ci.yml`](.github/workflows/ci.yml) lists the checks, among them a protocol test that runs the game's client sequence against a server started inside the test. `tools\tag.ps1` tags `v<version>` for the version in `ds3-blaze/Cargo.toml` on `main`. Pushing the tag runs the same checks, packs the archive, attests its build provenance and opens a draft release, whose notes [git-cliff](https://git-cliff.org) renders from `cliff.toml`; the maintainer adds a summary for players before publishing it. Commit messages follow [Conventional Commits](https://www.conventionalcommits.org/), with the types listed in `$Types` of `tools\check-commits.ps1`; a `Deploy:` trailer lands under "Action required" in the notes. With git-cliff installed, `git cliff --unreleased` previews the next release's notes.

The `proxy` and `ea-check` commands, used for protocol research, exist only in a build with the `research` feature, which release archives leave out:

```powershell
cargo build --features research --manifest-path ds3-blaze\Cargo.toml
```

Enabling the hooks in a clone runs two of the checks locally: the repository check before each commit and the naming check on each commit message. The naming check also refuses a commit on `main` unless it completes a merge:

```powershell
git config core.hooksPath .githooks
```

Personal values that must never be committed, such as an EA persona name or a home IP address, go one per line into `.git\info\sensitive.txt`. The check searches staged files for them; the file itself stays inside `.git`.

## Credits

- [Pocket Relay](https://github.com/PocketRelay) (Jacobtread, MIT): Blaze component ids and message field layouts, adapted to Dead Space 3. The headers of `components.rs`, `models.rs` and `game.rs` cite the sources.
- [blaze-ssl-async](https://github.com/jacobtread/blaze-ssl-async) and [tdf](https://crates.io/crates/tdf) (Jacobtread, MIT): SSLv3 and the TDF format, used as dependencies.
- [Aim4kill/BlazeSDK](https://github.com/Aim4kill/BlazeSDK): Blaze 3 command and notification definitions.

Reference copies of the upstream projects go into `vendor/`, which is not tracked:

```powershell
git clone https://github.com/PocketRelay/Server vendor/pocket-relay-server
git clone https://github.com/PocketRelay/Client vendor/pocket-relay-client
git clone https://github.com/PocketRelay/PocketRelayClientShared vendor/pocket-relay-client-shared
git clone https://github.com/jacobtread/blaze-ssl-async vendor/blaze-ssl-async
```

## License

[MIT](LICENSE). Dead Space 3 and Blaze belong to Electronic Arts. This project is not affiliated with EA and contains no game files.

[THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES) holds the licenses of the Pocket Relay and BlazeSDK material and of every crate compiled into the executables. `tools\notices.ps1` regenerates it from `Cargo.lock` with [cargo-about](https://github.com/EmbarkStudios/cargo-about) after a dependency change; CI fails while it is out of date.

//! Windows network findings for co-op over a VPN: the local part (the player's
//! VPN adapter, other VPN adapters, the network profile and the Windows
//! Firewall rules for the game and the server) and the route part (how traffic
//! to the other player leaves this PC).
//!
//! The data comes from the NetTCPIP, NetAdapter, NetConnection and NetSecurity
//! PowerShell modules, read by [`SCRIPT`] as `|`-separated records and parsed
//! into [`Records`]; both parts work on the parsed records only.

use crate::p2p::GAME_PORT;
use crate::powershell;
use ds3_blaze_core::vpn::is_vpn;
use std::collections::BTreeSet;
use std::net::{Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};

/// PowerShell script printing one record per line; `-Peer`, when given, is the
/// other player's address, and `-GamePort` the game's P2P port.
///
/// Records: `ROUTE|alias|description|local ip|prefix length|next hop|destination|ifindex`,
/// `ADAPTER|name|description|ifindex|ipv4 list|network category`,
/// `FIREWALL|profile|enabled|default inbound action|allow inbound rules`,
/// `RULE|program|name|direction|action|enabled|profiles|protocol|local ports|remote addresses|id`
/// for the rules bound to the game's or a ds3-blaze executable and for those
/// whose local ports name the game's port, `THIRDPARTY|product`.
const SCRIPT: &str = r#"param([string]$Peer, [string]$GamePort)
$ErrorActionPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
function Clean($value) { "$value" -replace '[|\r\n]', ' ' }
if ($Peer) {
    $found = Find-NetRoute -RemoteIPAddress $Peer
    $address = $found | Where-Object { $_.CimClass.CimClassName -eq 'MSFT_NetIPAddress' } | Select-Object -First 1
    $route = $found | Where-Object { $_.CimClass.CimClassName -eq 'MSFT_NetRoute' } | Select-Object -First 1
    if ($route) {
        $nic = Get-NetAdapter -InterfaceIndex $route.ifIndex -IncludeHidden
        "ROUTE|$(Clean $route.InterfaceAlias)|$(Clean $nic.InterfaceDescription)|$(Clean $address.IPAddress)|$(Clean $address.PrefixLength)|$(Clean $route.NextHop)|$(Clean $route.DestinationPrefix)|$($route.ifIndex)"
    }
}
Get-NetAdapter | Where-Object Status -eq 'Up' | ForEach-Object {
    $ips = (Get-NetIPAddress -InterfaceIndex $_.ifIndex -AddressFamily IPv4).IPAddress -join ','
    $category = (Get-NetConnectionProfile -InterfaceIndex $_.ifIndex).NetworkCategory
    "ADAPTER|$(Clean $_.Name)|$(Clean $_.InterfaceDescription)|$($_.ifIndex)|$(Clean $ips)|$(Clean $category)"
}
# The active store holds the settings in effect, group policy included; the
# default store reads NotConfigured for whatever is left at its default.
Get-NetFirewallProfile -PolicyStore ActiveStore | ForEach-Object { "FIREWALL|$($_.Name)|$($_.Enabled)|$($_.DefaultInboundAction)|$($_.AllowInboundRules)" }
Get-NetFirewallApplicationFilter | Where-Object { $_.Program -match '(?i)\\(deadspace3|ds3-blaze[^\\]*)\.exe$' } | ForEach-Object {
    $program = $_.Program
    $_ | Get-NetFirewallRule | ForEach-Object {
        $ports = $_ | Get-NetFirewallPortFilter
        "RULE|$(Clean $program)|$(Clean $_.DisplayName)|$($_.Direction)|$($_.Action)|$($_.Enabled)|$(Clean $_.Profile)|$(Clean $ports.Protocol)|$(Clean $ports.LocalPort)|$(Clean ($_ | Get-NetFirewallAddressFilter).RemoteAddress)|$(Clean $_.Name)"
    }
}
# Get-NetFirewallPortFilter on its own is denied without administrator rights,
# and under SilentlyContinue it then lists nothing; the firewall's COM API
# lists every rule without them. Its numbers and '*' are written as the
# NetSecurity cmdlets write them: direction 1 is inbound, protocol 17 is UDP,
# action 1 is Allow, profile bits 1, 2 and 4 are Domain, Private and Public.
$names = @{ 1 = 'Domain'; 2 = 'Private'; 4 = 'Public' }
(New-Object -ComObject HNetCfg.FwPolicy2).Rules | Where-Object { $_.Direction -eq 1 -and $_.Protocol -eq 17 -and ($_.LocalPorts -split ',') -contains $GamePort } | ForEach-Object {
    $program = if ($_.ApplicationName) { $_.ApplicationName } else { 'Any' }
    $action = if ($_.Action -eq 1) { 'Allow' } else { 'Block' }
    $mask = $_.Profiles
    $scope = if (($mask -band 7) -eq 7) { 'Any' } else { (@(1, 2, 4) | Where-Object { $mask -band $_ } | ForEach-Object { $names[$_] }) -join ', ' }
    $remote = if ($_.RemoteAddresses -eq '*') { 'Any' } else { $_.RemoteAddresses -replace ',', ' ' }
    "RULE|$(Clean $program)|$(Clean $_.Name)|Inbound|$action|$($_.Enabled)|$(Clean $scope)|UDP|$(Clean $_.LocalPorts)|$(Clean $remote)|"
}
Get-CimInstance -Namespace root/SecurityCenter2 -ClassName FirewallProduct | ForEach-Object { "THIRDPARTY|$(Clean $_.displayName)" }
"#;

/// File name of the game's executable, whose rules are matched by name since
/// its folder differs between installs.
const GAME_EXE: &str = "deadspace3.exe";

/// Next hop of a route to an address on the adapter's own network.
const ON_LINK: &str = "0.0.0.0";

/// Windows Firewall keyword for the networks of this PC's own addresses,
/// each the address under its adapter's mask.
pub const LOCAL_SUBNET: &str = "LocalSubnet";

/// Start of the display name of every rule [`Fix::rule_name`] names.
pub const OWN_PREFIX: &str = "ds3-blaze: ";

/// Starts of the internal names Windows gives the rules its prompt adds.
const PROMPT_IDS: [&str; 2] = ["TCP Query User{", "UDP Query User{"];

/// A VPN's network that [`LOCAL_SUBNET`] leaves out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VpnNetwork {
    /// The VPN client whose players hold addresses in it.
    pub vpn: &'static str,
    pub address: Ipv4Addr,
    pub prefix_length: u8,
}

impl VpnNetwork {
    /// Returns whether the network `address`/`prefix_length` holds this one.
    fn within(&self, address: Ipv4Addr, prefix_length: u8) -> bool {
        let mask = |length: u8| u32::MAX.checked_shl(32 - u32::from(length)).unwrap_or(0);
        prefix_length <= self.prefix_length
            && u32::from(self.address) & mask(prefix_length)
                == u32::from(address) & mask(prefix_length)
    }
}

impl std::fmt::Display for VpnNetwork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.address, self.prefix_length)
    }
}

/// Networks the firewall rules of [`crate::fix`] admit besides
/// [`LOCAL_SUBNET`]: those of VPN clients whose adapter holds its address
/// under a host mask (/32), which reduces [`LOCAL_SUBNET`] to this PC's own
/// address.
pub const VPN_NETWORKS: &[VpnNetwork] = &[VpnNetwork {
    vpn: "Tailscale",
    address: Ipv4Addr::new(100, 64, 0, 0),
    prefix_length: 10,
}];

/// Returns the remote addresses the firewall rules of [`crate::fix`] admit, separated
/// by commas: [`LOCAL_SUBNET`] and [`VPN_NETWORKS`].
pub fn admitted_remote() -> String {
    let mut entries = vec![LOCAL_SUBNET.to_string()];
    entries.extend(VPN_NETWORKS.iter().map(VpnNetwork::to_string));
    entries.join(",")
}

/// Returns the network a Windows Firewall remote address entry names: an
/// address alone, with a prefix length, or with a mask, as the firewall writes
/// it; `None` for a keyword, a range or a mask that is not contiguous.
fn network(entry: &str) -> Option<(Ipv4Addr, u8)> {
    let (address, suffix) = entry.split_once('/').unwrap_or((entry, "32"));
    let address = address.parse().ok()?;
    let prefix_length = match suffix.parse::<Ipv4Addr>() {
        Ok(mask) => {
            let bits = u32::from(mask);
            (bits.leading_ones() == bits.count_ones()).then_some(bits.count_ones())?
        }
        Err(_) => suffix.parse().ok().filter(|&length| length <= 32)?,
    };
    Some((address, u8::try_from(prefix_length).ok()?))
}

/// Returns the parts of [`LOCAL_SUBNET`] and [`VPN_NETWORKS`] that `remote`,
/// a rule's remote addresses, does not admit, [`LOCAL_SUBNET`] first.
fn missing_remote(remote: &str) -> Vec<String> {
    let entries: Vec<&str> = remote
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|entry| !entry.is_empty())
        .collect();
    let mut missing = Vec::new();
    if !entries
        .iter()
        .any(|entry| entry.eq_ignore_ascii_case(LOCAL_SUBNET))
    {
        missing.push("the local subnet".to_string());
    }
    let networks: Vec<(Ipv4Addr, u8)> = entries.iter().filter_map(|entry| network(entry)).collect();
    missing.extend(
        VPN_NETWORKS
            .iter()
            .filter(|vpn| {
                !networks
                    .iter()
                    .any(|&(address, length)| vpn.within(address, length))
            })
            .map(|vpn| format!("{}'s network {vpn}", vpn.vpn)),
    );
    missing
}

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

/// How much a finding matters, from least to most.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// A check passed.
    Ok,
    /// Something worth knowing that does not stop co-op.
    Note,
    /// Something that may stop co-op.
    Warning,
    /// Something that stops co-op.
    Problem,
}

/// Change that resolves a finding, carried out by the `fix` command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fix {
    /// Allows inbound UDP on the game's P2P port.
    GameRule,
    /// Makes the firewall rule of the ds3-blaze executable at this path the
    /// only one of ds3-blaze's for its copy, as
    /// [`crate::fix::program_rule_plan`] picks the rules it removes.
    ProgramRule(PathBuf),
    /// Sets the network of the adapter holding this address to Private.
    PrivateProfile(Ipv4Addr),
}

impl Fix {
    /// Returns the display name of the firewall rule the fix adds, or `None`
    /// when it adds none.
    ///
    /// Every name reads `ds3-blaze: allow <what the rule opens>`, so the rules
    /// sort together in the firewall's list: the game's port and its purpose
    /// for the game rule, the program's file name for the program rule.
    pub fn rule_name(&self) -> Option<String> {
        let opens = match self {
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
}

/// One result of a check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub severity: Severity,
    pub text: String,
    /// The change that resolves it, when one exists.
    pub fix: Option<Fix>,
}

impl Finding {
    fn new(severity: Severity, text: impl Into<String>) -> Self {
        Self {
            severity,
            text: text.into(),
            fix: None,
        }
    }

    fn with_fix(mut self, fix: Fix) -> Self {
        self.fix = Some(fix);
        self
    }
}

/// The player's own VPN adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Own {
    /// The adapter that holds this address.
    Address(Ipv4Addr),
    /// Every adapter whose name or description looks like a VPN's.
    AnyVpn,
}

/// What the local part checks on this PC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setup {
    pub own: Own,
    /// The executable that runs the server on this PC, `None` on a guest's.
    pub server: Option<PathBuf>,
    /// The executable that runs the direct link check on this PC, when it is
    /// not the game.
    pub checker: Option<PathBuf>,
}

/// Route to the other player as Windows chooses it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Route {
    pub alias: String,
    pub description: String,
    /// Address the route sends from, `None` when Windows names none.
    pub local_ip: Option<Ipv4Addr>,
    pub prefix_length: String,
    pub next_hop: String,
    pub destination: String,
    pub if_index: String,
}

/// A network adapter that is up.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Adapter {
    pub name: String,
    pub description: String,
    pub if_index: String,
    pub ipv4: Vec<Ipv4Addr>,
    /// Network category of its connection (`Public`, `Private` or
    /// `DomainAuthenticated`), `None` when Windows reports none.
    pub category: Option<String>,
}

impl Adapter {
    /// Returns whether the name or the description looks like a VPN adapter's.
    pub fn is_vpn(&self) -> bool {
        is_vpn(&self.name, &self.description)
    }

    /// Returns the name and the description as a finding shows them.
    fn label(&self) -> String {
        format!("\"{}\" ({})", self.name, self.description)
    }

    /// Returns the IPv4 addresses separated by commas.
    fn addresses(&self) -> String {
        let addresses: Vec<String> = self.ipv4.iter().map(Ipv4Addr::to_string).collect();
        addresses.join(", ")
    }
}

/// Windows Firewall state of one profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FirewallProfile {
    pub name: String,
    pub enabled: bool,
    /// `true` unless the default inbound action is `Allow`.
    pub blocks_inbound: bool,
    /// `true` when the profile ignores its inbound allow rules, as "Block all
    /// incoming connections" in Windows Security sets it.
    pub ignores_allow_rules: bool,
}

/// A Windows Firewall rule bound to the game's or a ds3-blaze executable.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rule {
    pub program: String,
    pub name: String,
    pub inbound: bool,
    pub allow: bool,
    pub enabled: bool,
    pub profiles: String,
    /// `Any`, `TCP`, `UDP` or a protocol number.
    pub protocol: String,
    pub local_ports: String,
    /// Remote addresses the rule admits: `Any`, a keyword such as
    /// [`LOCAL_SUBNET`], or addresses separated by spaces.
    pub remote: String,
    /// The rule's internal name, `Get-NetFirewallRule`'s `Name`; empty for the
    /// rules read through the firewall's COM API.
    pub id: String,
}

impl Rule {
    /// Returns whether the rule matches `protocol` (`TCP` or `UDP`).
    fn covers(&self, protocol: &str) -> bool {
        self.protocol.eq_ignore_ascii_case("any") || self.protocol.eq_ignore_ascii_case(protocol)
    }

    /// Returns whether the rule's local ports name `port` itself.
    fn opens(&self, port: u16) -> bool {
        let port = port.to_string();
        self.local_ports
            .split(|c: char| c == ',' || c.is_whitespace())
            .any(|listed| listed == port)
    }

    /// Returns whether the rule is an enabled inbound rule for firewall profile
    /// `profile`.
    fn applies_inbound(&self, profile: &str) -> bool {
        self.inbound
            && self.enabled
            && (self.profiles.eq_ignore_ascii_case("any") || self.profiles.contains(profile))
    }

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
}

/// Everything [`SCRIPT`] reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Records {
    pub route: Option<Route>,
    pub adapters: Vec<Adapter>,
    pub firewall: Vec<FirewallProfile>,
    pub rules: Vec<Rule>,
    pub third_party: Vec<String>,
}

impl Records {
    /// Returns the records in `text`, one per line; lines of other kinds are
    /// skipped and missing fields are empty.
    pub fn parse(text: &str) -> Self {
        let mut records = Self::default();
        for line in text.lines() {
            // PowerShell may start its UTF-8 output with a byte order mark.
            let line = line.trim_start_matches('\u{FEFF}');
            let fields: Vec<&str> = line.trim().split('|').map(str::trim).collect();
            let field = |i: usize| fields.get(i).copied().unwrap_or_default().to_string();
            let yes = |i: usize, word: &str| field(i).eq_ignore_ascii_case(word);
            match fields[0] {
                "ROUTE" => {
                    records.route = Some(Route {
                        alias: field(1),
                        description: field(2),
                        local_ip: field(3).parse().ok(),
                        prefix_length: field(4),
                        next_hop: field(5),
                        destination: field(6),
                        if_index: field(7),
                    })
                }
                "ADAPTER" => records.adapters.push(Adapter {
                    name: field(1),
                    description: field(2),
                    if_index: field(3),
                    ipv4: field(4)
                        .split(',')
                        .filter_map(|ip| ip.trim().parse().ok())
                        .collect(),
                    category: Some(field(5)).filter(|category| !category.is_empty()),
                }),
                "FIREWALL" => records.firewall.push(FirewallProfile {
                    name: field(1),
                    enabled: yes(2, "true"),
                    blocks_inbound: !yes(3, "allow"),
                    ignores_allow_rules: yes(4, "false"),
                }),
                "RULE" => records.rules.push(Rule {
                    program: field(1),
                    name: field(2),
                    inbound: yes(3, "inbound"),
                    allow: yes(4, "allow"),
                    enabled: yes(5, "true"),
                    profiles: field(6),
                    protocol: field(7),
                    local_ports: field(8),
                    remote: field(9),
                    id: field(10),
                }),
                "THIRDPARTY" => records.third_party.push(field(1)),
                _ => {}
            }
        }
        records
    }

    /// Returns the adapters `own` names.
    fn own_adapters(&self, own: &Own) -> Vec<&Adapter> {
        self.adapters
            .iter()
            .filter(|adapter| match own {
                Own::Address(address) => adapter.ipv4.contains(address),
                Own::AnyVpn => adapter.is_vpn(),
            })
            .collect()
    }
}

/// Reads the network settings through PowerShell, with the route to `peer`
/// when one is given.
///
/// # Errors
///
/// Returns the error of running PowerShell.
pub fn read(peer: Option<Ipv4Addr>) -> std::io::Result<Records> {
    let mut args = vec![("GamePort", GAME_PORT.to_string())];
    args.extend(peer.map(|peer| ("Peer", peer.to_string())));
    Ok(Records::parse(&powershell::run(SCRIPT, &args)?))
}

/// Returns the source address Windows picks for UDP to `peer`, without sending.
pub fn source_ip(peer: Ipv4Addr) -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((peer, 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) => Some(ip),
        std::net::IpAddr::V6(_) => None,
    }
}

/// Returns the VPN adapters that are up besides the ones `own` names.
pub fn other_vpn_adapters<'a>(records: &'a Records, own: &Own) -> Vec<&'a Adapter> {
    let own_adapters = records.own_adapters(own);
    records
        .adapters
        .iter()
        .filter(|adapter| adapter.is_vpn() && !own_adapters.contains(adapter))
        .collect()
}

/// Returns the findings about this PC: the player's VPN adapter, other VPN
/// adapters that are up, the network profile of the player's adapter, the
/// firewall rules for the game and, with [`Setup::server`], the server in that
/// profile, and the rules ds3-blaze owns for the executable that runs the
/// direct link check, or the server without one.
pub fn local(records: &Records, setup: &Setup) -> Vec<Finding> {
    let mut findings = Vec::new();
    let own_adapters = records.own_adapters(&setup.own);
    if own_adapters.is_empty() {
        findings.push(Finding::new(
            Severity::Problem,
            match setup.own {
                Own::Address(address) => format!(
                    "no adapter that is up holds {address}: connect the VPN or the network that \
                     gives this PC that address, or choose another"
                ),
                Own::AnyVpn => "no VPN adapter is up: connect the VPN".into(),
            },
        ));
    }
    for adapter in &own_adapters {
        findings.push(Finding::new(
            Severity::Ok,
            format!(
                "{} {} is up with {}",
                if adapter.is_vpn() {
                    "VPN adapter"
                } else {
                    "network adapter"
                },
                adapter.label(),
                adapter.addresses()
            ),
        ));
    }
    for adapter in other_vpn_adapters(records, &setup.own) {
        findings.push(Finding::new(
            Severity::Note,
            format!(
                "another VPN adapter is present: {} with {}; while that VPN is connected, it can \
                 take over the other player's traffic",
                adapter.label(),
                adapter.addresses()
            ),
        ));
    }
    for product in &records.third_party {
        findings.push(Finding::new(
            Severity::Warning,
            format!(
                "third-party firewall \"{product}\" is registered; its rules are not checked here"
            ),
        ));
    }
    let mut profiles = BTreeSet::new();
    for adapter in &own_adapters {
        match adapter.category.as_deref() {
            None => findings.push(Finding::new(
                Severity::Warning,
                format!(
                    "the network category of {} is unknown, so its firewall rules are not matched to a profile",
                    adapter.label()
                ),
            )),
            Some(category) => {
                let profile = profile_of(category);
                profiles.insert(profile);
                let address = match setup.own {
                    Own::Address(address) => Some(address),
                    Own::AnyVpn => adapter.ipv4.first().copied(),
                };
                findings.push(match (address, profile) {
                    // A physical network filed as Public may be shared with
                    // strangers, so only a VPN's is offered the Private
                    // profile.
                    (Some(address), "Public") if adapter.is_vpn() => Finding::new(
                        Severity::Note,
                        format!(
                            "Windows classifies the network of {} as Public, where the firewall blocks \
                             the most inbound traffic; Private suits a network of friends",
                            adapter.label()
                        ),
                    )
                    .with_fix(Fix::PrivateProfile(address)),
                    // The server's firewall rules admit the local subnet, so
                    // everyone on that network reaches it.
                    (_, "Public") if setup.server.is_some() => Finding::new(
                        Severity::Warning,
                        format!(
                            "Windows classifies the network of {} as Public, so anyone on it can reach the \
                             server; make sure you trust everyone on this network or play over a VPN",
                            adapter.label()
                        ),
                    ),
                    _ => Finding::new(
                        Severity::Ok,
                        format!(
                            "Windows classifies the network of {} as {category}, firewall profile {profile}",
                            adapter.label()
                        ),
                    ),
                });
            }
        }
    }
    for profile in profiles {
        check_firewall(records, setup, profile, &mut findings);
    }
    if let Some(home) = setup.checker.as_deref().or(setup.server.as_deref()) {
        check_ownership(records, home, &mut findings);
    }
    findings
}

/// Returns the firewall profile name Windows applies to network category
/// `category`.
fn profile_of(category: &str) -> &'static str {
    match category {
        "Private" => "Private",
        "DomainAuthenticated" => "Domain",
        _ => "Public",
    }
}

/// Adds the findings about firewall profile `profile` and the rules in it for
/// the game and the executables `setup` names.
fn check_firewall(records: &Records, setup: &Setup, profile: &str, findings: &mut Vec<Finding>) {
    let Some(state) = records
        .firewall
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(profile))
    else {
        findings.push(Finding::new(
            Severity::Warning,
            format!("the Windows Firewall state of the {profile} profile is unreadable"),
        ));
        return;
    };
    if !state.enabled {
        findings.push(Finding::new(
            Severity::Ok,
            format!("Windows Firewall is off for the {profile} profile"),
        ));
        return;
    }
    findings.push(Finding::new(
        Severity::Ok,
        format!(
            "Windows Firewall is on for the {profile} profile, unsolicited inbound traffic is {}",
            if state.blocks_inbound {
                "blocked by default"
            } else {
                "allowed by default"
            }
        ),
    ));
    if state.ignores_allow_rules {
        // Every rule below would read as admitting traffic the profile drops.
        findings.push(Finding::new(
            Severity::Problem,
            format!(
                "Windows Firewall blocks all incoming connections in the {profile} profile, \
                 including those its rules allow; clear \"Blocks all incoming connections\" \
                 for this network in Windows Security"
            ),
        ));
        return;
    }
    // The game rule `fix` adds opens the port for any program.
    let game = |rule: &Rule| {
        rule.program.to_lowercase().ends_with(GAME_EXE)
            || (rule.program.eq_ignore_ascii_case("any") && rule.opens(GAME_PORT))
    };
    check_program(
        records,
        state,
        Program {
            name: GAME_EXE.into(),
            role: "the game's P2P traffic",
            protocols: &["UDP"],
            fix: Fix::GameRule,
        },
        &game,
        findings,
    );
    let server = setup.server.as_deref();
    if let Some(checker) = setup.checker.as_deref()
        && server != Some(checker)
    {
        check_blocks(records, state, checker, findings);
        check_checker_rule(records, state, checker, findings);
    }
    if let Some(server) = server {
        let runs_server = |rule: &Rule| same_path(&rule.program, server);
        check_program(
            records,
            state,
            Program {
                name: server.display().to_string(),
                role: "Blaze and QoS",
                protocols: &["TCP", "UDP"],
                fix: Fix::ProgramRule(server.to_path_buf()),
            },
            &runs_server,
            findings,
        );
    }
}

/// Adds a problem for each enabled rule that blocks inbound UDP to `checker`,
/// the executable that runs the direct link check, in the firewall profile
/// `state`.
fn check_blocks(
    records: &Records,
    state: &FirewallProfile,
    checker: &Path,
    findings: &mut Vec<Finding>,
) {
    // The check needs no allow rule of its own: it sends from the port it
    // listens on, so the firewall lets the other side's packets in as
    // answers. A block rule for its executable drops them all the same.
    let blocks = records.rules.iter().filter(|rule| {
        !rule.allow
            && rule.applies_inbound(&state.name)
            && rule.covers("UDP")
            && same_path(&rule.program, checker)
    });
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
}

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
    let current = fix.rule_name();
    for older in records.rules.iter().filter(|rule| {
        rule.ours() && same_path(&rule.program, home) && Some(&rule.name) != current.as_ref()
    }) {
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
            format!(
                "rules for a ds3-blaze copy in {folder} remain; this copy's next rule change \
                 removes them"
            ),
        ));
    }
}

/// An executable whose inbound rules a finding is about.
struct Program {
    name: String,
    /// What the executable receives.
    role: &'static str,
    protocols: &'static [&'static str],
    /// The change that adds a rule allowing it.
    fix: Fix,
}

/// Adds the findings about the inbound rules for `program` that `matches`
/// picks, in the firewall profile `state`.
fn check_program(
    records: &Records,
    state: &FirewallProfile,
    program: Program,
    matches: &dyn Fn(&Rule) -> bool,
    findings: &mut Vec<Finding>,
) {
    let profile = &state.name;
    let rules: Vec<&Rule> = records
        .rules
        .iter()
        .filter(|rule| matches(rule) && rule.applies_inbound(profile))
        .collect();
    for protocol in program.protocols {
        let covering: Vec<&&Rule> = rules.iter().filter(|r| r.covers(protocol)).collect();
        // Block rules win over allow rules in Windows Firewall.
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
            let ports =
                if allow.local_ports.eq_ignore_ascii_case("any") || allow.local_ports.is_empty() {
                    String::new()
                } else {
                    format!(", local ports {}", allow.local_ports)
                };
            findings.push(Finding::new(
                Severity::Ok,
                format!(
                    "rule \"{}\" allows inbound {protocol} to {} ({}){ports}",
                    allow.name, program.name, program.role
                ),
            ));
        } else if state.blocks_inbound {
            findings.push(
                Finding::new(
                    Severity::Warning,
                    format!(
                        "no rule allows inbound {protocol} to {} ({}) in the {profile} profile, \
                         where inbound traffic is blocked by default",
                        program.name, program.role
                    ),
                )
                .with_fix(program.fix.clone()),
            );
        }
    }
    let name = program.fix.rule_name();
    // Rules of another name belong to the player or the game's installer and
    // are left as they are.
    let Some(rule) = rules
        .iter()
        .find(|rule| rule.allow && Some(&rule.name) == name.as_ref())
    else {
        return;
    };
    let text = if rule.remote.eq_ignore_ascii_case("any") {
        let mut admitted = vec!["the local subnet".to_string()];
        admitted.extend(
            VPN_NETWORKS
                .iter()
                .map(|vpn| format!("{}'s network {vpn}", vpn.vpn)),
        );
        format!(
            "rule \"{}\" admits {} ({}) from any address; the fix limits it to {}",
            rule.name,
            program.name,
            program.role,
            admitted.join(" and ")
        )
    } else {
        let missing = missing_remote(&rule.remote);
        if missing.is_empty() {
            return;
        }
        format!(
            "rule \"{}\" leaves out {} for {} ({}); the fix adds {}",
            rule.name,
            missing.join(" and "),
            program.name,
            program.role,
            if missing.len() == 1 { "it" } else { "them" }
        )
    };
    findings.push(Finding::new(Severity::Note, text).with_fix(program.fix));
}

/// Returns the findings about traffic to `peer`: whether Windows has a route,
/// whether it leaves through the adapter `own` names with the other player on
/// that adapter's network, and whether `source`, the address a UDP socket
/// connected to `peer` sends from, is the player's own.
///
/// When a finding is a warning or a problem, the other VPN adapters that are up
/// are named as a possible cause.
pub fn route(
    records: &Records,
    peer: Ipv4Addr,
    own: &Own,
    source: Option<Ipv4Addr>,
) -> Vec<Finding> {
    let Some(route) = &records.route else {
        return vec![Finding::new(
            Severity::Problem,
            format!(
                "Windows has no route to {peer}: this PC is not on the other player's network, \
                 the VPN or the LAN, or the address is wrong"
            ),
        )];
    };
    let mut findings = Vec::new();
    let leaves = format!(
        "traffic to {peer} leaves through \"{}\" ({}) from {}/{}",
        route.alias,
        route.description,
        route.local_ip.map(|ip| ip.to_string()).unwrap_or_default(),
        route.prefix_length
    );
    let own_adapters = records.own_adapters(own);
    let through_own = match own {
        Own::Address(_) => own_adapters
            .iter()
            .any(|adapter| adapter.if_index == route.if_index),
        Own::AnyVpn => is_vpn(&route.alias, &route.description),
    };
    // Under Own::AnyVpn a route through a VPN adapter makes that adapter the
    // player's, so the other VPN adapters are the ones besides it. A route
    // through any other adapter leaves every VPN adapter a candidate for the
    // player's own, none of them another.
    let others: Vec<&Adapter> = match own {
        Own::Address(_) => other_vpn_adapters(records, own),
        Own::AnyVpn if through_own => records
            .adapters
            .iter()
            .filter(|adapter| adapter.is_vpn() && adapter.if_index != route.if_index)
            .collect(),
        Own::AnyVpn => Vec::new(),
    };
    if through_own {
        findings.push(Finding::new(Severity::Ok, leaves));
        if route.next_hop == ON_LINK {
            findings.push(Finding::new(
                Severity::Ok,
                "the other player is on the adapter's own network, with no gateway in between",
            ));
        } else {
            findings.push(Finding::new(
                Severity::Warning,
                format!(
                    "the route passes gateway {}: the other player is not on the same VPN network as this PC, \
                     or another VPN routes this address",
                    route.next_hop
                ),
            ));
        }
        let expected = match own {
            Own::Address(address) => Some(*address),
            Own::AnyVpn => route.local_ip,
        };
        if let (Some(source), Some(expected)) = (source, expected)
            && source != expected
        {
            findings.push(Finding::new(
                Severity::Warning,
                format!("a test socket picks source {source}, not {expected}: another tunnel may take the traffic"),
            ));
        }
    } else {
        findings.push(Finding::new(
            Severity::Problem,
            match own {
                Own::Address(address) => format!(
                    "{leaves}, not through the adapter holding {address}: the other player's address is not \
                     on your VPN network, or another VPN takes it over"
                ),
                Own::AnyVpn => format!(
                    "{leaves}, which is not a known VPN adapter: the other player's address is not on the VPN \
                     network, or the VPN adapter is down"
                ),
            },
        ));
        if *own == Own::AnyVpn {
            for adapter in &own_adapters {
                findings.push(Finding::new(
                    Severity::Note,
                    format!(
                        "VPN adapter {} is up with {}: the other player's address should be on its network",
                        adapter.label(),
                        adapter.addresses()
                    ),
                ));
            }
        }
    }
    // Without an adapter of the player's, the local part reports the missing
    // address, and every VPN adapter would count as another.
    if !own_adapters.is_empty() && findings.iter().any(|f| f.severity >= Severity::Warning) {
        for adapter in others {
            findings.push(Finding::new(
                Severity::Warning,
                format!(
                    "VPN adapter {} with {} may be the cause if its VPN is connected: disconnect \
                     that VPN and check again",
                    adapter.label(),
                    adapter.addresses()
                ),
            ));
        }
    }
    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEER: Ipv4Addr = Ipv4Addr::new(26, 0, 0, 2);
    const OWN: Ipv4Addr = Ipv4Addr::new(26, 0, 0, 1);

    fn radmin() -> Adapter {
        Adapter {
            name: "Radmin VPN".into(),
            description: "Famatech Radmin VPN Ethernet Adapter".into(),
            if_index: "7".into(),
            ipv4: vec![OWN],
            category: Some("Public".into()),
        }
    }

    fn other_vpn() -> Adapter {
        Adapter {
            name: "ProtonVPN".into(),
            description: "WireGuard Tunnel".into(),
            if_index: "9".into(),
            ipv4: vec![Ipv4Addr::new(10, 2, 0, 2)],
            category: Some("Public".into()),
        }
    }

    fn wifi() -> Adapter {
        Adapter {
            name: "Wi-Fi".into(),
            description: "Intel Wi-Fi 6 AX201".into(),
            if_index: "12".into(),
            ipv4: vec![Ipv4Addr::new(192, 168, 1, 5)],
            category: Some("Private".into()),
        }
    }

    fn route_through(adapter: &Adapter, next_hop: &str) -> Route {
        Route {
            alias: adapter.name.clone(),
            description: adapter.description.clone(),
            local_ip: adapter.ipv4.first().copied(),
            prefix_length: "8".into(),
            next_hop: next_hop.into(),
            destination: "26.0.0.0/8".into(),
            if_index: adapter.if_index.clone(),
        }
    }

    fn records(route: Option<Route>, adapters: Vec<Adapter>) -> Records {
        Records {
            route,
            adapters,
            ..Default::default()
        }
    }

    fn worst(findings: &[Finding]) -> Severity {
        findings
            .iter()
            .map(|f| f.severity)
            .max()
            .unwrap_or(Severity::Ok)
    }

    fn mentions(findings: &[Finding], severity: Severity, text: &str) -> bool {
        findings
            .iter()
            .any(|f| f.severity == severity && f.text.contains(text))
    }

    #[test]
    fn rule_names_share_one_pattern() {
        assert_eq!(
            Fix::GameRule.rule_name(),
            Some(format!("ds3-blaze: allow UDP {GAME_PORT} (game P2P)"))
        );
        assert_eq!(
            Fix::ProgramRule(PathBuf::from(r"C:\Games\ds3-blaze.exe")).rule_name(),
            Some("ds3-blaze: allow ds3-blaze.exe".into())
        );
        assert_eq!(Fix::PrivateProfile(Ipv4Addr::LOCALHOST).rule_name(), None);
    }

    #[test]
    fn parse_reads_every_record_kind() {
        let text = "\u{FEFF}ROUTE|Radmin VPN|Famatech Radmin VPN Ethernet Adapter|26.0.0.1|8|0.0.0.0|26.0.0.0/8|7\r\n\
            ADAPTER|Radmin VPN|Famatech  VPN  Adapter|7|26.0.0.1,26.0.0.9|Public\r\n\
            ADAPTER|Ethernet|Realtek|3||\r\n\
            FIREWALL|Public|True|Block|False\r\n\
            FIREWALL|Private|False|Allow|True\r\n\
            RULE|C:\\Games\\deadspace3.exe|Dead Space 3|Inbound|Allow|True|Private, Public|UDP|Any|LocalSubnet\r\n\
            THIRDPARTY|Some Firewall\r\n\
            noise from a module\r\n\
            \r\n";
        let records = Records::parse(text);
        let route = records.route.expect("a route");
        assert_eq!(route.local_ip, Some(OWN));
        assert_eq!(route.next_hop, ON_LINK);
        assert_eq!(route.if_index, "7");
        assert_eq!(records.adapters.len(), 2);
        assert_eq!(
            records.adapters[0].ipv4,
            vec![OWN, Ipv4Addr::new(26, 0, 0, 9)]
        );
        assert_eq!(records.adapters[0].category.as_deref(), Some("Public"));
        assert!(records.adapters[1].ipv4.is_empty());
        assert_eq!(records.adapters[1].category, None);
        assert!(records.firewall[0].enabled && records.firewall[0].blocks_inbound);
        assert!(records.firewall[0].ignores_allow_rules);
        assert!(!records.firewall[1].enabled && !records.firewall[1].blocks_inbound);
        assert!(!records.firewall[1].ignores_allow_rules);
        let rule = &records.rules[0];
        assert!(rule.inbound && rule.allow && rule.enabled);
        assert_eq!(rule.profiles, "Private, Public");
        assert_eq!(rule.remote, LOCAL_SUBNET);
        assert_eq!(records.third_party, ["Some Firewall"]);
    }

    #[test]
    fn route_through_the_own_adapter_on_its_network_passes() {
        let radmin = radmin();
        let records = records(Some(route_through(&radmin, ON_LINK)), vec![radmin, wifi()]);
        for own in [Own::Address(OWN), Own::AnyVpn] {
            let findings = route(&records, PEER, &own, Some(OWN));
            assert_eq!(worst(&findings), Severity::Ok, "{own:?}: {findings:?}");
        }
    }

    #[test]
    fn address_no_adapter_holds_blames_no_vpn() {
        let radmin = radmin();
        let records = records(Some(route_through(&radmin, ON_LINK)), vec![radmin]);
        let findings = route(
            &records,
            PEER,
            &Own::Address(Ipv4Addr::new(10, 9, 9, 9)),
            Some(OWN),
        );
        assert!(mentions(
            &findings,
            Severity::Problem,
            "not through the adapter holding 10.9.9.9"
        ));
        assert!(
            !findings.iter().any(|f| f.text.contains("may be the cause")),
            "{findings:?}"
        );
    }

    #[test]
    fn no_route_is_a_problem() {
        let findings = route(
            &records(None, vec![radmin()]),
            PEER,
            &Own::Address(OWN),
            None,
        );
        assert!(mentions(&findings, Severity::Problem, "no route"));
    }

    #[test]
    fn route_through_another_adapter_is_a_problem() {
        let wifi = wifi();
        let records = records(
            Some(route_through(&wifi, "192.168.1.1")),
            vec![radmin(), wifi],
        );
        for own in [Own::Address(OWN), Own::AnyVpn] {
            let findings = route(&records, PEER, &own, None);
            assert!(
                mentions(&findings, Severity::Problem, "\"Wi-Fi\""),
                "{own:?}: {findings:?}"
            );
        }
        // Without a chosen address the VPN adapter is the player's own, not
        // the cause.
        let findings = route(&records, PEER, &Own::AnyVpn, None);
        assert!(
            !findings.iter().any(|f| f.text.contains("may be the cause")),
            "{findings:?}"
        );
        assert!(mentions(&findings, Severity::Note, "\"Radmin VPN\""));
    }

    #[test]
    fn route_through_another_vpn_adapter_fails_against_the_chosen_address() {
        let other = other_vpn();
        let records = records(Some(route_through(&other, ON_LINK)), vec![radmin(), other]);
        let findings = route(
            &records,
            PEER,
            &Own::Address(OWN),
            Some(Ipv4Addr::new(10, 2, 0, 2)),
        );
        assert!(mentions(
            &findings,
            Severity::Problem,
            "not through the adapter holding 26.0.0.1"
        ));
        assert!(mentions(
            &findings,
            Severity::Warning,
            "\"ProtonVPN\" (WireGuard Tunnel) with 10.2.0.2 may be the cause if its VPN is connected"
        ));
        // Any adapter that looks like a VPN passes without a chosen address.
        assert!(!mentions(
            &route(&records, PEER, &Own::AnyVpn, None),
            Severity::Problem,
            ""
        ));
    }

    #[test]
    fn gateway_in_between_is_a_warning() {
        let radmin = radmin();
        let records = records(Some(route_through(&radmin, "26.0.0.254")), vec![radmin]);
        let findings = route(&records, PEER, &Own::Address(OWN), Some(OWN));
        assert!(mentions(&findings, Severity::Warning, "gateway 26.0.0.254"));
        assert_eq!(worst(&findings), Severity::Warning);
    }

    #[test]
    fn source_other_than_the_chosen_address_is_a_warning() {
        let radmin = radmin();
        let records = records(Some(route_through(&radmin, ON_LINK)), vec![radmin]);
        let findings = route(
            &records,
            PEER,
            &Own::Address(OWN),
            Some(Ipv4Addr::new(10, 2, 0, 2)),
        );
        assert!(mentions(
            &findings,
            Severity::Warning,
            "source 10.2.0.2, not 26.0.0.1"
        ));
    }

    #[test]
    fn other_vpn_adapter_is_named_by_route_only_when_it_fails() {
        let radmin = radmin();
        let passing = records(
            Some(route_through(&radmin, ON_LINK)),
            vec![radmin.clone(), other_vpn()],
        );
        let findings = route(&passing, PEER, &Own::Address(OWN), Some(OWN));
        assert_eq!(worst(&findings), Severity::Ok, "{findings:?}");
        assert!(!findings.iter().any(|f| f.text.contains("ProtonVPN")));

        let failing = records(
            Some(route_through(&radmin, "26.0.0.254")),
            vec![radmin, other_vpn()],
        );
        let findings = route(&failing, PEER, &Own::Address(OWN), Some(OWN));
        assert!(mentions(&findings, Severity::Warning, "\"ProtonVPN\""));
    }

    fn setup(own: Own) -> Setup {
        let window = PathBuf::from(r"C:\Games\ds3-blaze\ds3-blaze.exe");
        Setup {
            own,
            server: Some(window.clone()),
            checker: Some(window),
        }
    }

    fn public_firewall(blocks_inbound: bool) -> Vec<FirewallProfile> {
        vec![FirewallProfile {
            name: "Public".into(),
            enabled: true,
            blocks_inbound,
            ignores_allow_rules: false,
        }]
    }

    #[test]
    fn a_profile_that_ignores_its_allow_rules_is_a_problem() {
        let mut records = records(None, vec![radmin()]);
        records.firewall = public_firewall(true);
        records.firewall[0].ignores_allow_rules = true;
        let mut game = rule("Any", "UDP", true);
        game.local_ports = GAME_PORT.to_string();
        records.rules = vec![game];
        let findings = local(&records, &setup(Own::Address(OWN)));
        assert!(
            mentions(
                &findings,
                Severity::Problem,
                "blocks all incoming connections in the Public profile"
            ),
            "{findings:?}"
        );
        assert!(
            !findings.iter().any(|f| f.text.starts_with("rule ")),
            "{findings:?}"
        );
    }

    fn rule(program: &str, protocol: &str, allow: bool) -> Rule {
        Rule {
            program: program.into(),
            name: format!("{program} {protocol}"),
            inbound: true,
            allow,
            enabled: true,
            profiles: "Public".into(),
            protocol: protocol.into(),
            local_ports: "Any".into(),
            remote: "Any".into(),
            id: String::new(),
        }
    }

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

    #[test]
    fn rules_the_prompt_added_are_replaced() {
        let findings = host_findings(vec![
            prompted(&window(), "TCP", true),
            prompted(&window(), "UDP", true),
        ]);
        let note = finding_with(
            &findings,
            r"Windows added 2 rules for C:\Games\ds3-blaze\ds3-blaze.exe",
        );
        assert_eq!(note.severity, Severity::Note);
        assert_eq!(note.fix, Some(Fix::ProgramRule(window())));
        // The prompt's rules let the server through until the fix runs.
        assert!(
            !findings
                .iter()
                .any(|f| f.text.starts_with("no rule allows") && f.text.contains("Blaze and QoS")),
            "{findings:?}"
        );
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
        assert!(
            leftovers[0].text.contains(r"C:\Games\ds3-blaze-0.2.0"),
            "{findings:?}"
        );
        assert_eq!(leftovers[0].severity, Severity::Note);
        assert_eq!(leftovers[0].fix, None);
    }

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

    #[test]
    fn missing_own_adapter_is_a_problem() {
        let records = records(None, vec![wifi()]);
        let findings = local(&records, &setup(Own::Address(OWN)));
        assert!(mentions(
            &findings,
            Severity::Problem,
            "no adapter that is up holds 26.0.0.1"
        ));
        let findings = local(&records, &setup(Own::AnyVpn));
        assert!(mentions(
            &findings,
            Severity::Problem,
            "no VPN adapter is up"
        ));
    }

    #[test]
    fn other_vpn_adapter_is_a_note_of_the_local_part() {
        let records = records(None, vec![radmin(), other_vpn()]);
        let findings = local(&records, &setup(Own::Address(OWN)));
        assert!(mentions(
            &findings,
            Severity::Note,
            "another VPN adapter is present: \"ProtonVPN\""
        ));
    }

    #[test]
    fn public_network_offers_the_private_profile() {
        let records = records(None, vec![radmin()]);
        let findings = local(&records, &setup(Own::Address(OWN)));
        let public = findings
            .iter()
            .find(|f| f.text.contains("as Public"))
            .expect("a Public finding");
        assert_eq!(public.severity, Severity::Note);
        assert_eq!(public.fix, Some(Fix::PrivateProfile(OWN)));
    }

    #[test]
    fn a_lan_adapter_is_not_called_a_vpn_adapter() {
        let wifi = wifi();
        let address = wifi.ipv4[0];
        let findings = local(&records(None, vec![wifi]), &setup(Own::Address(address)));
        assert!(
            mentions(&findings, Severity::Ok, "network adapter \"Wi-Fi\""),
            "{findings:?}"
        );
        assert!(
            !mentions(&findings, Severity::Ok, "VPN adapter"),
            "{findings:?}"
        );
    }

    #[test]
    fn a_guest_on_a_public_physical_network_keeps_its_profile() {
        let mut wifi = wifi();
        wifi.category = Some("Public".into());
        let address = wifi.ipv4[0];
        let records = records(None, vec![wifi]);
        let guest = Setup {
            own: Own::Address(address),
            server: None,
            checker: None,
        };
        let findings = local(&records, &guest);
        let public = findings
            .iter()
            .find(|f| f.text.contains("as Public"))
            .expect("a Public finding");
        assert_eq!(public.severity, Severity::Ok, "{public:?}");
        assert_eq!(public.fix, None);
    }

    #[test]
    fn a_host_on_a_public_physical_network_is_warned_of_strangers() {
        let mut wifi = wifi();
        wifi.category = Some("Public".into());
        let address = wifi.ipv4[0];
        let records = records(None, vec![wifi]);
        let findings = local(&records, &setup(Own::Address(address)));
        let public = findings
            .iter()
            .find(|f| f.text.contains("as Public"))
            .expect("a Public finding");
        assert_eq!(public.severity, Severity::Warning, "{public:?}");
        assert!(public.text.contains("play over a VPN"), "{public:?}");
        assert_eq!(public.fix, None);
    }

    #[test]
    fn a_host_on_a_private_physical_network_is_not_warned() {
        let wifi = wifi();
        let address = wifi.ipv4[0];
        let findings = local(&records(None, vec![wifi]), &setup(Own::Address(address)));
        assert!(
            mentions(&findings, Severity::Ok, "as Private"),
            "{findings:?}"
        );
    }

    #[test]
    fn own_rule_open_to_any_address_is_narrowed() {
        let server = setup(Own::Address(OWN)).server.expect("a server");
        let mut records = records(None, vec![radmin()]);
        records.firewall = public_firewall(true);
        let mut game = rule("Any", "UDP", true);
        game.name = Fix::GameRule.rule_name().expect("a rule name");
        game.local_ports = GAME_PORT.to_string();
        let mut serving = rule(&server.display().to_string(), "Any", true);
        serving.name = Fix::ProgramRule(server.clone())
            .rule_name()
            .expect("a rule name");
        records.rules = vec![game.clone(), serving.clone()];
        let findings = local(&records, &setup(Own::Address(OWN)));
        let narrowing: Vec<&Finding> = findings
            .iter()
            .filter(|f| f.text.contains("from any address"))
            .collect();
        assert_eq!(narrowing.len(), 2, "{findings:?}");
        assert!(narrowing.iter().all(|f| f.severity == Severity::Note));
        assert_eq!(narrowing[0].fix, Some(Fix::GameRule));
        assert_eq!(narrowing[1].fix, Some(Fix::ProgramRule(server)));

        game.remote = LOCAL_SUBNET.into();
        serving.remote = LOCAL_SUBNET.into();
        records.rules = vec![game.clone(), serving.clone()];
        let findings = local(&records, &setup(Own::Address(OWN)));
        assert!(
            !findings.iter().any(|f| f.text.contains("from any address")),
            "{findings:?}"
        );
        let widening: Vec<&Finding> = findings
            .iter()
            .filter(|f| {
                f.text
                    .contains("leaves out Tailscale's network 100.64.0.0/10")
            })
            .collect();
        assert_eq!(widening.len(), 2, "{findings:?}");
        assert_eq!(widening[0].fix, Some(Fix::GameRule));

        // Windows Firewall writes the network under a mask.
        game.remote = "LocalSubnet 100.64.0.0/255.192.0.0".into();
        serving.remote = "LocalSubnet 100.64.0.0/255.192.0.0".into();
        records.rules = vec![game, serving];
        let findings = local(&records, &setup(Own::Address(OWN)));
        assert!(
            !findings
                .iter()
                .any(|f| matches!(f.fix, Some(Fix::GameRule | Fix::ProgramRule(_)))),
            "{findings:?}"
        );
    }

    #[test]
    fn remote_entries_are_read_as_networks() {
        assert_eq!(
            network("100.64.0.0/255.192.0.0"),
            Some((Ipv4Addr::new(100, 64, 0, 0), 10))
        );
        assert_eq!(
            network("100.64.0.0/10"),
            Some((Ipv4Addr::new(100, 64, 0, 0), 10))
        );
        assert_eq!(network("26.0.0.1"), Some((Ipv4Addr::new(26, 0, 0, 1), 32)));
        assert_eq!(network("0.0.0.0/0"), Some((Ipv4Addr::UNSPECIFIED, 0)));
        assert_eq!(network(LOCAL_SUBNET), None);
        assert_eq!(network("10.0.0.0/255.0.255.0"), None);
        assert_eq!(network("10.0.0.1-10.0.0.9"), None);
    }

    #[test]
    fn a_wider_network_admits_the_vpn_network() {
        assert_eq!(
            missing_remote("LocalSubnet,100.0.0.0/8"),
            Vec::<String>::new()
        );
        assert_eq!(
            missing_remote("LocalSubnet 100.100.0.0/16"),
            ["Tailscale's network 100.64.0.0/10"]
        );
        assert_eq!(missing_remote("100.64.0.0/10"), ["the local subnet"]);
        assert_eq!(admitted_remote(), "LocalSubnet,100.64.0.0/10");
    }

    #[test]
    fn rule_of_another_name_open_to_any_address_is_left_alone() {
        let mut records = records(None, vec![radmin()]);
        records.firewall = public_firewall(true);
        records.rules = vec![rule(r"C:\Games\deadspace3.exe", "UDP", true)];
        let findings = local(&records, &setup(Own::Address(OWN)));
        assert!(
            !findings.iter().any(|f| f.text.contains("from any address")),
            "{findings:?}"
        );
    }

    #[test]
    fn block_rule_is_a_problem() {
        let mut records = records(None, vec![radmin()]);
        records.firewall = public_firewall(true);
        records.rules = vec![
            rule(r"C:\Games\deadspace3.exe", "UDP", true),
            rule(r"D:\Old\DeadSpace3.exe", "Any", false),
        ];
        let findings = local(&records, &setup(Own::Address(OWN)));
        assert!(mentions(
            &findings,
            Severity::Problem,
            "blocks inbound UDP to deadspace3.exe"
        ));
    }

    #[test]
    fn missing_rule_needs_a_fix_only_where_inbound_is_blocked() {
        let server = setup(Own::Address(OWN)).server.expect("a server");
        let mut records = records(None, vec![radmin()]);
        records.firewall = public_firewall(true);
        records.rules = vec![rule(
            &server.display().to_string().to_uppercase(),
            "TCP",
            true,
        )];
        let findings = local(&records, &setup(Own::Address(OWN)));
        let fixes: Vec<(&str, &Option<Fix>)> = findings
            .iter()
            .filter(|f| f.severity == Severity::Warning)
            .map(|f| (f.text.as_str(), &f.fix))
            .collect();
        assert_eq!(fixes.len(), 2, "{fixes:?}");
        assert!(fixes[0].0.contains("inbound UDP to deadspace3.exe"));
        assert_eq!(fixes[0].1, &Some(Fix::GameRule));
        assert!(
            fixes[1]
                .0
                .contains("inbound UDP to C:\\Games\\ds3-blaze\\ds3-blaze.exe")
        );
        assert_eq!(fixes[1].1, &Some(Fix::ProgramRule(server)));
        assert!(mentions(&findings, Severity::Ok, "allows inbound TCP"));

        records.firewall = public_firewall(false);
        let findings = local(&records, &setup(Own::Address(OWN)));
        assert!(
            findings.iter().all(|f| f.severity < Severity::Warning),
            "{findings:?}"
        );
    }

    #[test]
    fn rule_for_another_copy_of_the_server_does_not_count() {
        let mut records = records(None, vec![radmin()]);
        records.firewall = public_firewall(true);
        records.rules = vec![rule(r"D:\Old\ds3-blaze.exe", "Any", true)];
        let findings = local(&records, &setup(Own::Address(OWN)));
        assert!(mentions(
            &findings,
            Severity::Warning,
            "inbound TCP to C:\\Games\\ds3-blaze\\ds3-blaze.exe"
        ));
    }

    #[test]
    fn guest_gets_no_server_findings() {
        let mut records = records(None, vec![radmin()]);
        records.firewall = public_firewall(true);
        let guest = Setup {
            own: Own::Address(OWN),
            server: None,
            checker: None,
        };
        let findings = local(&records, &guest);
        assert!(!findings.iter().any(|f| f.text.contains("Blaze and QoS")));
        assert!(mentions(&findings, Severity::Warning, "deadspace3.exe"));
    }

    #[test]
    fn a_block_rule_for_the_checking_window_is_a_problem_on_a_guest() {
        let window = PathBuf::from(r"C:\Games\ds3-blaze\ds3-blaze.exe");
        let guest = Setup {
            own: Own::Address(OWN),
            server: None,
            checker: Some(window.clone()),
        };
        let mut records = records(None, vec![radmin()]);
        records.firewall = public_firewall(true);
        // Windows adds a rule like this when its "Allow access" prompt is
        // cancelled; the path is the one it records, in lower case.
        let mut block = rule(&window.display().to_string().to_lowercase(), "UDP", false);
        block.name = "ds3-blaze".into();
        records.rules = vec![block];
        let findings = local(&records, &guest);
        assert!(
            mentions(
                &findings,
                Severity::Problem,
                "rule \"ds3-blaze\" blocks inbound UDP to C:\\Games\\ds3-blaze\\ds3-blaze.exe \
                 (the direct link check)"
            ),
            "{findings:?}"
        );

        // Without a rule naming it, Windows asks when the check starts.
        records.rules.clear();
        let findings = local(&records, &guest);
        let note = finding_with(&findings, "no rule names");
        assert_eq!(note.severity, Severity::Note);
        assert_eq!(note.fix, Some(Fix::ProgramRule(window.clone())));
    }

    #[test]
    fn port_rule_without_a_program_counts_as_the_games() {
        let guest = Setup {
            own: Own::Address(OWN),
            server: None,
            checker: None,
        };
        let mut records = records(None, vec![radmin()]);
        records.firewall = public_firewall(true);
        let mut port_rule = rule("Any", "UDP", true);
        port_rule.local_ports = format!("{} {GAME_PORT}", GAME_PORT - 1);
        records.rules = vec![port_rule.clone()];
        let findings = local(&records, &guest);
        assert!(
            mentions(
                &findings,
                Severity::Ok,
                "allows inbound UDP to deadspace3.exe"
            ),
            "{findings:?}"
        );

        // A port that only starts with the game's does not count.
        port_rule.local_ports = format!("{GAME_PORT}0");
        records.rules = vec![port_rule.clone()];
        assert!(mentions(
            &local(&records, &guest),
            Severity::Warning,
            "deadspace3.exe"
        ));

        // Nor does a rule for another program on the same port.
        port_rule.program = r"C:\Tools\other.exe".into();
        port_rule.local_ports = GAME_PORT.to_string();
        records.rules = vec![port_rule];
        assert!(mentions(
            &local(&records, &guest),
            Severity::Warning,
            "deadspace3.exe"
        ));
    }
}

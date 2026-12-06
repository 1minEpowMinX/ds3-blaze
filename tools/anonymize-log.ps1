<#
.SYNOPSIS
Writes a copy of ds3-blaze logs with personal data removed, ready to attach to
a bug report.

.DESCRIPTION
Reads each log and writes <name>.anonymized.log next to it; the original is
left as it is. In the copy:

- the values of the tags in $HiddenTags become <hidden>;
- the hex dumps of bodies that did not parse as TDF become <hidden>;
- every IPv4 address outside $KeptRanges becomes a label such as <ip1>, written
  dotted, as the "IP" number of a TDF address and as the inip and qosip numbers
  of a QoS query alike. One address gets the same label in every file of a run,
  so the log still shows which players share an address.

Version fields ($VersionTags) are left alone, since their values look like
addresses.

Logs of the proxy command hold the EA account's own data and are refused: no
copy is written for them.

Works in Windows PowerShell 5.1 and in PowerShell 7.

.PARAMETER Path
Log files, or folders whose *.log files are read. Files already ending in
.anonymized.log are skipped.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File .\anonymize-log.ps1 .\logs\ds3-blaze-20261206-003716.log

.EXAMPLE
powershell -ExecutionPolicy Bypass -File .\anonymize-log.ps1 .\logs
#>
param(
    [Parameter(Mandatory = $true, ValueFromRemainingArguments = $true)]
    [string[]]$Path
)

$ErrorActionPreference = 'Stop'

# Kept in step with HIDDEN_TAGS in ds3-blaze/core/src/fire.rs, which masks the
# same tags in logs written from now on.
$HiddenTags = @('HWID', 'MAC', 'PNAM', 'UDEV', 'XREF')
$HiddenValue = '<hidden>'
$VersionTags = @('BSDK', 'CVER', 'DSDK', 'SVER')
$OutputSuffix = '.anonymized.log'
# Lines that only a log of the proxy command contains.
$ProxyMarkers = @('] proxy mode: ', ', forwarding getServerInstance to EA at ')

# Address ranges left as they are: none of them identifies a player outside
# the player's own PC or local network. Each entry is a base address and a
# prefix length.
$KeptRanges = @(
    @('0.0.0.0', 8),
    @('10.0.0.0', 8),
    @('127.0.0.0', 8),
    @('169.254.0.0', 16),
    @('172.16.0.0', 12),
    @('192.168.0.0', 16),
    @('224.0.0.0', 4),
    @('255.255.255.255', 32)
)

$Utf8 = New-Object System.Text.UTF8Encoding -ArgumentList $false
$Octet = '(?:25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])'
$DottedPattern = "(?<![0-9.])$Octet\.$Octet\.$Octet\.$Octet(?![0-9.])"
$Labels = @{}

function ConvertTo-AddressNumber([string]$Dotted) {
    $value = [uint32]0
    foreach ($part in $Dotted.Split('.')) {
        $value = [uint32](($value * 256) + [uint32]$part)
    }
    return $value
}

function ConvertTo-DottedAddress([uint32]$Value) {
    $parts = foreach ($shift in 24, 16, 8, 0) {
        [math]::Floor($Value / [math]::Pow(2, $shift)) % 256
    }
    return $parts -join '.'
}

$KeptMasks = foreach ($range in $KeptRanges) {
    $size = [math]::Pow(2, 32 - $range[1])
    [pscustomobject]@{
        Start = [double](ConvertTo-AddressNumber $range[0])
        End   = [double](ConvertTo-AddressNumber $range[0]) + $size - 1
    }
}

function Get-AddressLabel([uint32]$Value) {
    $number = [double]$Value
    foreach ($range in $KeptMasks) {
        if ($number -ge $range.Start -and $number -le $range.End) {
            return $null
        }
    }
    $key = ConvertTo-DottedAddress $Value
    if (-not $Labels.ContainsKey($key)) {
        $Labels[$key] = "<ip$($Labels.Count + 1)>"
    }
    return $Labels[$key]
}

# Returns the label for a dotted address, or the address itself when it is kept.
function Get-DottedReplacement([string]$Dotted) {
    $label = Get-AddressLabel (ConvertTo-AddressNumber $Dotted)
    if ($label) { return $label }
    return $Dotted
}

# Returns the label for an address written as a 32-bit number, signed or not,
# or the number itself when the address is kept or the text is out of range.
function Get-NumberReplacement([string]$Number) {
    $value = [int64]0
    if (-not [int64]::TryParse($Number, [ref]$value)) { return $Number }
    if ($value -lt 0) { $value += 4294967296 }
    if ($value -lt 0 -or $value -gt 4294967295) { return $Number }
    $label = Get-AddressLabel ([uint32]$value)
    if ($label) { return $label }
    return $Number
}

function Protect-Line([string]$Line) {
    $tags = $HiddenTags -join '|'
    $hidden = [regex]::Match($Line, "^(\s*)""($tags)"": ")
    if ($hidden.Success) {
        return "$($hidden.Groups[1].Value)""$($hidden.Groups[2].Value)"": $HiddenValue,"
    }
    $Line = [regex]::Replace($Line, '(\(TDF parse stopped\) raw: ).*$', "`${1}$HiddenValue")
    $Line = [regex]::Replace($Line, '(remaining dump: )\[[^\]]*\]', "`${1}$HiddenValue")

    $versions = $VersionTags -join '|'
    if ($Line -match "^\s*""($versions)"": ") {
        return $Line
    }
    $Line = [regex]::Replace($Line, $DottedPattern, {
            param($m) Get-DottedReplacement $m.Value
        })
    $Line = [regex]::Replace($Line, '^(\s*"IP": )([0-9]+)(,?)$', {
            param($m) $m.Groups[1].Value + (Get-NumberReplacement $m.Groups[2].Value) + $m.Groups[3].Value
        })
    $Line = [regex]::Replace($Line, '([?&](?:inip|qosip)=)(-?[0-9]+)', {
            param($m) $m.Groups[1].Value + (Get-NumberReplacement $m.Groups[2].Value)
        })
    return $Line
}

# Returns the anonymized text of a log, or $null for a log of the proxy command.
function Protect-Log([string]$Text) {
    foreach ($marker in $ProxyMarkers) {
        if ($Text.Contains($marker)) { return $null }
    }
    # Splitting on \n alone keeps a \r at the end of each line of a CRLF file;
    # every pattern stops before it, so the line endings come out unchanged.
    $lines = $Text.Split("`n")
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $ending = ''
        if ($lines[$i].EndsWith("`r")) {
            $ending = "`r"
            $lines[$i] = $lines[$i].Substring(0, $lines[$i].Length - 1)
        }
        $lines[$i] = (Protect-Line $lines[$i]) + $ending
    }
    return $lines -join "`n"
}

$files = foreach ($item in $Path) {
    $resolved = Get-Item -LiteralPath $item
    if ($resolved.PSIsContainer) {
        Get-ChildItem -LiteralPath $resolved.FullName -Filter '*.log' -File
    } else {
        $resolved
    }
}
$files = @($files | Where-Object { -not $_.Name.EndsWith($OutputSuffix) })
if ($files.Count -eq 0) {
    throw "No log files found in: $($Path -join ', ')"
}

$refused = 0
foreach ($file in $files) {
    $text = [System.IO.File]::ReadAllText($file.FullName, $Utf8)
    $clean = Protect-Log $text
    if ($null -eq $clean) {
        Write-Warning "$($file.Name): a log of the proxy command holds EA account data; no copy written. Do not send this file."
        $refused++
        continue
    }
    $target = Join-Path $file.DirectoryName ($file.BaseName + $OutputSuffix)
    [System.IO.File]::WriteAllText($target, $clean, $Utf8)
    Write-Output "$($file.Name) -> $(Split-Path -Leaf $target)"
}
if ($Labels.Count -gt 0) {
    Write-Output "Addresses replaced: $($Labels.Count)"
}
if ($refused -gt 0) {
    exit 1
}

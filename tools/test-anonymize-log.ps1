<#
.SYNOPSIS
Fails when anonymize-log.ps1 leaves personal data in a log or changes anything
else.

.DESCRIPTION
Writes made-up logs to a temporary folder, runs anonymize-log.ps1 on them with
the PowerShell that runs this script, and compares the copies with the
expected text. Every value in the fixtures is invented.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File .\tools\test-anonymize-log.ps1
#>

$ErrorActionPreference = 'Stop'
$Script = Join-Path $PSScriptRoot 'anonymize-log.ps1'
$Shell = (Get-Process -Id $PID).Path
$Utf8 = New-Object System.Text.UTF8Encoding -ArgumentList $false
$Work = Join-Path ([System.IO.Path]::GetTempPath()) ("anonymize-log-test-" + [guid]::NewGuid())
$Failures = New-Object System.Collections.Generic.List[string]
# A Cyrillic name, built from code points so that this file stays ASCII.
$Friend = -join [char[]](0x0414, 0x0440, 0x0443, 0x0433, 0x5F, 0x31)

function Write-Fixture([string]$Name, [string]$Text) {
    $file = Join-Path $Work $Name
    [System.IO.File]::WriteAllText($file, $Text, $Utf8)
    return $file
}

function Read-Output([string]$Name) {
    $file = Join-Path $Work ([System.IO.Path]::GetFileNameWithoutExtension($Name) + '.anonymized.log')
    if (-not (Test-Path -LiteralPath $file)) { return $null }
    return [System.IO.File]::ReadAllText($file, $Utf8)
}

function Invoke-Anonymize([string[]]$Arguments) {
    # Windows PowerShell turns each stderr line of a native command into an
    # error record, which 'Stop' would raise; the exit code is checked instead.
    $ErrorActionPreference = 'Continue'
    $output = & $Shell -NoProfile -ExecutionPolicy Bypass -File $Script @Arguments 2>&1
    return [pscustomobject]@{ Code = $LASTEXITCODE; Output = ($output | Out-String) }
}

function Assert-Equal([string]$Case, $Expected, $Actual) {
    if ($Expected -cne $Actual) {
        $Failures.Add("${Case}:`n--- expected`n$Expected`n--- actual`n$Actual")
    }
}

function Assert-True([string]$Case, [bool]$Condition, [string]$Detail = '') {
    if (-not $Condition) { $Failures.Add("${Case}: $Detail") }
}

# Joins lines with LF, as ds3-blaze writes them.
function Join-Lines([string[]]$Lines) { return ($Lines -join "`n") + "`n" }

New-Item -ItemType Directory -Path $Work | Out-Null
try {
    # Personal tags are masked whatever their value; their neighbours are not.
    $in = Join-Lines @(
        '00:00:01.000 [blaze#2] <- Request seq=3 Util->PreAuth (0x0009->0x0007) error=0x0000 options=0x0 len=99',
        '{',
        '  "CINF": {',
        '    "BSDK": "3.19.7.0 (3.19.07.0)",',
        '    "DSDK": "8.18.8.0",',
        '    "HWID": "",',
        '    "LOC": 1701729619,',
        '    "MAC": "0a:1b:2c:3d:4e:5f",',
        '  },',
        '}',
        '00:00:02.000 [blaze#2] <- Request seq=9 AssociationLists->SetUsersToList (0x0019->0x0004) error=0x0000 options=0x0 len=99',
        '{',
        '  "BIDL": [',
        '    {',
        '      "BLID": 0,',
        "      ""PNAM"": ""$Friend"",",
        '      "XREF": 1000000000123,',
        '    }',
        '  ],',
        '  "UDEV": "Example Router WAN Device 1",',
        '}'
    )
    $out = Join-Lines @(
        '00:00:01.000 [blaze#2] <- Request seq=3 Util->PreAuth (0x0009->0x0007) error=0x0000 options=0x0 len=99',
        '{',
        '  "CINF": {',
        '    "BSDK": "3.19.7.0 (3.19.07.0)",',
        '    "DSDK": "8.18.8.0",',
        '    "HWID": <hidden>,',
        '    "LOC": 1701729619,',
        '    "MAC": <hidden>,',
        '  },',
        '}',
        '00:00:02.000 [blaze#2] <- Request seq=9 AssociationLists->SetUsersToList (0x0019->0x0004) error=0x0000 options=0x0 len=99',
        '{',
        '  "BIDL": [',
        '    {',
        '      "BLID": 0,',
        '      "PNAM": <hidden>,',
        '      "XREF": <hidden>,',
        '    }',
        '  ],',
        '  "UDEV": <hidden>,',
        '}'
    )
    Write-Fixture 'tags.log' $in | Out-Null
    $run = Invoke-Anonymize @((Join-Path $Work 'tags.log'))
    Assert-Equal 'exit code, tags' 0 $run.Code
    Assert-Equal 'personal tags' $out (Read-Output 'tags.log')
    Assert-Equal 'original left as it is' $in ([System.IO.File]::ReadAllText((Join-Path $Work 'tags.log'), $Utf8))

    # Addresses outside the kept ranges get one label per address, in every
    # notation; kept ranges and version strings stay.
    # 203.0.113.7 = 3405803783 = -889163513 as a signed 32-bit number.
    $in = Join-Lines @(
        '00:00:01.000 [redirector] listening on 203.0.113.7:42127 (SSLv3, bypass certificate)',
        '00:00:01.000 [redirector] listening on 127.0.0.1:42127 (SSLv3, bypass certificate)',
        '00:00:02.000 [qos] 203.0.113.7:61535: GET /qos/firetype?vers=1&rqid=3&rqsc=3&inip=-1062731516&inpt=3659',
        '00:00:02.000 [qos] 198.51.100.20:61535: GET /qos/firetype?vers=1&rqid=3&qosip=-889163513&inpt=3659',
        '00:00:03.000 [blaze#2] network info: address Some(AddressPair { external: IpPort { ip: 198.51.100.20, port: 3659 }, internal: IpPort { ip: 192.168.1.4, port: 3659 } }), NAT type 1',
        '      "EXIP": {',
        '        "IP": 3405803783,',
        '        "PORT": 3659,',
        '      },',
        '      "INIP": {',
        '        "IP": 3232235780,',
        '        "PORT": 3659,',
        '      },',
        '    "SKEY": "1,203.0.113.7:8999,deadspace-3-pc,10,50,50,50,50,0,12",',
        '  "SVER": "Blaze 3.15.8.0 (example)",',
        '    "ADRS": "10.20.30.40",',
        '    "PSA": "172.20.1.1",',
        '    "VERS": "1.2.3.4.5",',
        '    "TIME": "300.1.1.1",',
        '00:00:04.000 [blaze#3] 100.64.0.9:5000: connected'
    )
    $out = Join-Lines @(
        '00:00:01.000 [redirector] listening on <ip1>:42127 (SSLv3, bypass certificate)',
        '00:00:01.000 [redirector] listening on 127.0.0.1:42127 (SSLv3, bypass certificate)',
        '00:00:02.000 [qos] <ip1>:61535: GET /qos/firetype?vers=1&rqid=3&rqsc=3&inip=-1062731516&inpt=3659',
        '00:00:02.000 [qos] <ip2>:61535: GET /qos/firetype?vers=1&rqid=3&qosip=<ip1>&inpt=3659',
        '00:00:03.000 [blaze#2] network info: address Some(AddressPair { external: IpPort { ip: <ip2>, port: 3659 }, internal: IpPort { ip: 192.168.1.4, port: 3659 } }), NAT type 1',
        '      "EXIP": {',
        '        "IP": <ip1>,',
        '        "PORT": 3659,',
        '      },',
        '      "INIP": {',
        '        "IP": 3232235780,',
        '        "PORT": 3659,',
        '      },',
        '    "SKEY": "1,<ip1>:8999,deadspace-3-pc,10,50,50,50,50,0,12",',
        '  "SVER": "Blaze 3.15.8.0 (example)",',
        '    "ADRS": "10.20.30.40",',
        '    "PSA": "172.20.1.1",',
        '    "VERS": "1.2.3.4.5",',
        '    "TIME": "300.1.1.1",',
        '00:00:04.000 [blaze#3] <ip3>:5000: connected'
    )
    Write-Fixture 'addresses.log' $in | Out-Null
    $run = Invoke-Anonymize @((Join-Path $Work 'addresses.log'))
    Assert-Equal 'exit code, addresses' 0 $run.Code
    Assert-Equal 'addresses' $out (Read-Output 'addresses.log')
    Assert-True 'address count reported' ($run.Output -match 'Addresses replaced: 3') $run.Output

    # Hex dumps of unparsed bodies are hidden.
    $in = Join-Lines @(
        '{',
        '  "ABCD": 1,',
        '... (ERR) cause: unexpected end, (cursor: 9) (remaining: 3 byte(s)) (remaining dump: [10, 20, 30])',
        '(TDF parse stopped) raw: 0a 1b 2c 3d'
    )
    $out = Join-Lines @(
        '{',
        '  "ABCD": 1,',
        '... (ERR) cause: unexpected end, (cursor: 9) (remaining: 3 byte(s)) (remaining dump: <hidden>)',
        '(TDF parse stopped) raw: <hidden>'
    )
    Write-Fixture 'dump.log' $in | Out-Null
    Invoke-Anonymize @((Join-Path $Work 'dump.log')) | Out-Null
    Assert-Equal 'hex dumps' $out (Read-Output 'dump.log')

    # A log saved with CRLF keeps CRLF, and a log already masked by the
    # server stays as it is.
    $in = "  ""MAC"": <hidden>,`r`n  ""PNAM"": ""Friend"",`r`n00:00:01.000 [qos] 203.0.113.7:1: x`r`n"
    $out = "  ""MAC"": <hidden>,`r`n  ""PNAM"": <hidden>,`r`n00:00:01.000 [qos] <ip1>:1: x`r`n"
    Write-Fixture 'crlf.log' $in | Out-Null
    Invoke-Anonymize @((Join-Path $Work 'crlf.log')) | Out-Null
    Assert-Equal 'CRLF and masked input' $out (Read-Output 'crlf.log')

    # The copy is UTF-8 without a byte order mark, and non-ASCII text survives.
    $bytes = [System.IO.File]::ReadAllBytes((Join-Path $Work 'tags.anonymized.log'))
    Assert-True 'no byte order mark' (-not ($bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB)) ''
    $in = Join-Lines @("00:00:01.000 [qos] 10.0.0.5 calls itself $Friend")
    Write-Fixture 'unicode.log' $in | Out-Null
    Invoke-Anonymize @((Join-Path $Work 'unicode.log')) | Out-Null
    Assert-Equal 'non-ASCII text' $in (Read-Output 'unicode.log')

    # A proxy log is refused: no copy, a warning and exit code 1.
    $in = Join-Lines @(
        '00:00:01.000 [main] log file: logs\ds3-blaze-20000101-000000.log',
        '00:00:01.000 [main] proxy mode: the log holds the account''s data from EA, keep it private'
    )
    Write-Fixture 'proxy.log' $in | Out-Null
    $run = Invoke-Anonymize @((Join-Path $Work 'proxy.log'))
    Assert-Equal 'exit code, proxy' 1 $run.Code
    Assert-True 'proxy log has no copy' ($null -eq (Read-Output 'proxy.log')) ''
    Assert-True 'proxy warning' ($run.Output -match 'proxy command') $run.Output

    # A folder is read for *.log files, skipping earlier copies; one address
    # keeps its label across the files of a run.
    $folder = Join-Path $Work 'folder'
    New-Item -ItemType Directory -Path $folder | Out-Null
    [System.IO.File]::WriteAllText((Join-Path $folder 'a.log'), "x 198.51.100.1:1`n", $Utf8)
    [System.IO.File]::WriteAllText((Join-Path $folder 'b.log'), "x 198.51.100.2:1 198.51.100.1:1`n", $Utf8)
    [System.IO.File]::WriteAllText((Join-Path $folder 'c.anonymized.log'), "x`n", $Utf8)
    [System.IO.File]::WriteAllText((Join-Path $folder 'notes.txt'), "198.51.100.1`n", $Utf8)
    $run = Invoke-Anonymize @($folder)
    Assert-Equal 'exit code, folder' 0 $run.Code
    $names = (Get-ChildItem -LiteralPath $folder -Name | Sort-Object) -join ','
    Assert-Equal 'folder files' 'a.anonymized.log,a.log,b.anonymized.log,b.log,c.anonymized.log,notes.txt' $names
    Assert-Equal 'label in first file' "x <ip1>:1`n" ([System.IO.File]::ReadAllText((Join-Path $folder 'a.anonymized.log'), $Utf8))
    Assert-Equal 'label across files' "x <ip2>:1 <ip1>:1`n" ([System.IO.File]::ReadAllText((Join-Path $folder 'b.anonymized.log'), $Utf8))

    # A missing path fails.
    $run = Invoke-Anonymize @((Join-Path $Work 'missing.log'))
    Assert-True 'missing file fails' ($run.Code -ne 0) "exit code $($run.Code)"
} finally {
    Remove-Item -LiteralPath $Work -Recurse -Force
}

if ($Failures.Count -gt 0) {
    $Failures | ForEach-Object { Write-Host $_ -ForegroundColor Red }
    Write-Host "$($Failures.Count) check(s) failed." -ForegroundColor Red
    exit 1
}
Write-Output "All checks passed ($($PSVersionTable.PSEdition) $($PSVersionTable.PSVersion))."
# $LASTEXITCODE still holds the 1 of the run that was meant to fail, and a
# GitHub Actions step ends with 'exit $LASTEXITCODE' after the script.
exit 0

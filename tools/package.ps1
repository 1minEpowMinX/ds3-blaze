<#
.SYNOPSIS
Builds ds3-blaze in release mode and packs the files a player needs into a zip:
the window, the command line, the README, the license and the third-party notices.

.DESCRIPTION
The archive holds the files listed in $entries, laid out so that the commands
in README.md run from the unpacked folder. Build
by-products in target\release (.pdb, .d, deps, incremental) stay out. A
<archive>.sha256 file with the archive's SHA-256 is written next to it.

.PARAMETER Tag
Release tag the version must match, as "v<version>"; the script fails on a
mismatch. Omitted, the version is not checked.

.PARAMETER OutDir
Directory the archive is written to. Defaults to dist\ in the repository root.

.PARAMETER SkipBuild
Packs the existing release executables without running cargo.

.OUTPUTS
The full path of the archive.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File .\tools\package.ps1
#>
param(
    [string]$Tag,
    [string]$OutDir,
    [string]$WintunPath,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent $PSScriptRoot
$Manifest = Join-Path $Root 'ds3-blaze\Cargo.toml'
if (-not $OutDir) { $OutDir = Join-Path $Root 'dist' }

$WintunVersion = '0.14.1'
$WintunUrl = "https://www.wintun.net/builds/wintun-$WintunVersion.zip"
$WintunZipSha256 = '07c256185d6ee3652e09fa55c0b673e2624b565e02c4b9091c79ca7d2f24ef51'
$WintunDllSha256 = 'e5da8447dc2c320edc0fc52fa01885c103de8c118481f683643cacc3220dafce'

# cargo owns the names, version and target directory; nothing here repeats them
# except the packages that build the players' executables.
$metadata = cargo metadata --no-deps --format-version 1 --manifest-path $Manifest | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
function Get-BinName([string]$PackageName) {
    $package = $metadata.packages | Where-Object name -eq $PackageName
    if (-not $package) { throw "package $PackageName not found in the workspace" }
    ($package.targets | Where-Object { $_.kind -contains 'bin' }).name
}
# The archive is named after the window, the executable players open.
$window = Get-BinName 'ds3-blaze-gui'
$cli = Get-BinName 'ds3-blaze-cli'
$version = ($metadata.packages | Where-Object name -eq 'ds3-blaze-gui').version
if ($Tag -and $Tag -ne "v$version") {
    throw "tag $Tag does not match crate version $version (expected v$version)"
}

if (-not $SkipBuild) {
    cargo build --release --locked --manifest-path $Manifest
    if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
}

$entries = [ordered]@{}
foreach ($bin in $window, $cli) {
    $exe = Join-Path $metadata.target_directory "release\$bin.exe"
    if (-not (Test-Path $exe)) { throw "$exe not found; build without -SkipBuild" }
    $entries["$bin.exe"] = $exe
}
$entries['README.md'] = Join-Path $Root 'README.md'
$entries['LICENSE'] = Join-Path $Root 'LICENSE'
$entries['THIRD_PARTY_NOTICES'] = Join-Path $Root 'THIRD_PARTY_NOTICES'

# Bundle WireGuard's unmodified signed wintun.dll (Prebuilt Binaries License;
# text reproduced in THIRD_PARTY_NOTICES) for the built-in Steam SDR tunnel.
$tempDir = $null
if (-not $WintunPath) {
    $localWintun = Join-Path $OutDir 'wintun.dll'
    if (Test-Path $localWintun) {
        $WintunPath = $localWintun
    } else {
        $tempDir = Join-Path ([IO.Path]::GetTempPath()) ("ds3-blaze-wintun-" + [Guid]::NewGuid().ToString('N'))
        New-Item -ItemType Directory -Force $tempDir | Out-Null
        $wintunZip = Join-Path $tempDir "wintun-$WintunVersion.zip"
        Invoke-WebRequest -Uri $WintunUrl -OutFile $wintunZip
        $zipHash = (Get-FileHash -Algorithm SHA256 $wintunZip).Hash.ToLowerInvariant()
        if ($zipHash -ne $WintunZipSha256) {
            throw "wintun-$WintunVersion.zip SHA-256 mismatch: expected $WintunZipSha256, got $zipHash"
        }
        Expand-Archive -Path $wintunZip -DestinationPath $tempDir -Force
        $WintunPath = Join-Path $tempDir 'wintun\bin\amd64\wintun.dll'
    }
}
if (-not (Test-Path $WintunPath)) { throw "wintun.dll not found at $WintunPath" }
$dllHash = (Get-FileHash -Algorithm SHA256 $WintunPath).Hash.ToLowerInvariant()
if ($dllHash -ne $WintunDllSha256) {
    throw "wintun.dll SHA-256 mismatch: expected $WintunDllSha256, got $dllHash"
}
$entries['wintun.dll'] = $WintunPath

$name = "$window-$version-windows-x64"
New-Item -ItemType Directory -Force $OutDir | Out-Null
$archive = Join-Path (Resolve-Path $OutDir).Path "$name.zip"
if (Test-Path $archive) { Remove-Item -Force $archive }

# Entries are added one by one with '/' separators: Compress-Archive in Windows
# PowerShell 5.1 stores '\', which unzip on other systems keeps in file names.
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
$zip = [IO.Compression.ZipFile]::Open($archive, [IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($entry in $entries.GetEnumerator()) {
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
            $zip, $entry.Value, $entry.Key, [IO.Compression.CompressionLevel]::Optimal) | Out-Null
    }
} finally {
    $zip.Dispose()
    if ($tempDir -and (Test-Path $tempDir)) {
        Remove-Item -Recurse -Force $tempDir
    }
}

$hash = (Get-FileHash -Algorithm SHA256 $archive).Hash.ToLowerInvariant()
# sha256sum format, so `sha256sum -c` verifies it.
[IO.File]::WriteAllText("$archive.sha256", "$hash  $name.zip`n")

Write-Host "packed $archive"
$archive

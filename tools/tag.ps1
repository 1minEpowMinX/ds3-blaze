<#
.SYNOPSIS
Creates the annotated release tag v<version> on HEAD, with a plain-text changelog
rendered by git-cliff as its message.

.DESCRIPTION
The version is the one tools\package.ps1 checks the tag against: the version of
the ds3-blaze-gui package. The message holds the commits since the previous
release tag, grouped by the commit parsers of cliff.toml and laid out by
tools\tag-message.tera, and is printed before the tag is created.

The script fails when git-cliff is not on PATH, when the working tree has
uncommitted changes, when HEAD is not on main or differs from origin/main, and
when the tag exists already. It does not push the tag.

.PARAMETER DryRun
Prints the message without creating the tag.

.OUTPUTS
The tag name.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File .\tools\tag.ps1 -DryRun
#>
param([switch]$DryRun)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root
$Template = Join-Path $PSScriptRoot 'tag-message.tera'

if (-not (Get-Command git-cliff -ErrorAction SilentlyContinue)) {
    throw 'git-cliff not found on PATH; install it from https://git-cliff.org'
}

$metadata = cargo metadata --no-deps --format-version 1 --manifest-path (Join-Path $Root 'ds3-blaze\Cargo.toml') | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
$version = ($metadata.packages | Where-Object name -eq 'ds3-blaze-gui').version
$tag = "v$version"

# The release workflow builds the tagged commit, so the tag goes on a commit
# that is already on origin's main and has passed its CI there.
if (git status --porcelain) { throw 'the working tree has uncommitted changes' }
$branch = git rev-parse --abbrev-ref HEAD
if ($branch -ne 'main') { throw "HEAD is on $branch; check out main" }
$head = git rev-parse HEAD
$remote = git rev-parse origin/main
if ($head -ne $remote) { throw "main ($head) differs from origin/main ($remote); push or pull first" }
git rev-parse -q --verify "refs/tags/$tag" | Out-Null
if ($LASTEXITCODE -eq 0) { throw "tag $tag exists already" }

# git-cliff writes the file in UTF-8, which git tag -F reads as it is; a
# message passed through the pipeline would be re-encoded by Windows PowerShell.
$messageFile = Join-Path ([IO.Path]::GetTempPath()) "ds3-blaze-$tag-message.txt"
try {
    git-cliff --config cliff.toml --body-file $Template --unreleased --tag $tag --output $messageFile
    if ($LASTEXITCODE -ne 0) { throw 'git-cliff failed' }
    Write-Host ([IO.File]::ReadAllText($messageFile).Trim())
    if (-not $DryRun) {
        # whitespace keeps lines that start with '#', which the default strip
        # mode removes, and drops the blank lines around the message.
        git tag --annotate --cleanup=whitespace --file $messageFile $tag
        if ($LASTEXITCODE -ne 0) { throw 'git tag failed' }
        Write-Host "created $tag; publish it with: git push origin refs/tags/$tag"
    }
} finally {
    Remove-Item -Force -ErrorAction SilentlyContinue $messageFile
}
$tag

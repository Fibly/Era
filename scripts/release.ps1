<#
.SYNOPSIS
    Era's release helper: verifies version tags and cuts releases.

.EXAMPLE
    powershell -File scripts\release.ps1 --verify-tag v0.2.0
    powershell -File scripts\release.ps1 patch
#>
param(
    [string]$VerifyTag,
    [ValidateSet("patch", "minor", "major")]
    [string]$Increment = "patch"
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot

# Not named "Git": a function with that name would shadow the git
# executable and recurse into itself (call depth overflow).
function Invoke-Git([string[]]$Arguments) {
    # Windows PowerShell 5.1 turns ANY native stderr line into a terminating
    # error while $ErrorActionPreference is "Stop" — even harmless git CRLF
    # notices, and even when stderr is redirected to a file. Relax the
    # preference just for the call, keep stderr out of stdout via a file, and
    # decide from the exit code alone.
    $errFile = Join-Path ([IO.Path]::GetTempPath()) ("git-" + [IO.Path]::GetRandomFileName() + ".err")
    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        $out = & git @Arguments 2>$errFile
    } finally {
        $ErrorActionPreference = $prevEap
    }
    if ($LASTEXITCODE -ne 0) {
        $err = (Get-Content $errFile -Raw | Out-String).Trim()
        if (-not $err) { $err = "git $($Arguments -join ' ') failed (exit $LASTEXITCODE)." }
        throw $err
    }
    Remove-Item -LiteralPath $errFile -Force -ErrorAction SilentlyContinue
    return (($out | Out-String).Trim())
}

function ReadVersion {
    $cargo = Get-Content (Join-Path $root "Cargo.toml") -Raw
    if ($cargo -notmatch '(?m)^\[package\]\s*\r?\nname = "era"\s*\r?\nversion = "([^"]+)"') {
        throw "Could not find the era package version in Cargo.toml."
    }
    return $Matches[1]
}

function AssertStable([string]$version) {
    if ($version -notmatch '^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$') {
        throw "The current version must be a stable major.minor.patch version."
    }
    if (($version.Split(".") | ForEach-Object { [int]$_ } | Where-Object { $_ -gt 65535 })) {
        throw "Each version component must fit the Windows identity package limit (65535)."
    }
}

function Bump([string]$version, [string]$step) {
    $parts = $version.Split(".") | ForEach-Object { [int]$_ }
    $index = @{ major = 0; minor = 1; patch = 2 }[$step]
    $parts[$index] += 1
    for ($i = $index + 1; $i -lt 3; $i++) { $parts[$i] = 0 }
    if (($parts | Where-Object { $_ -gt 65535 })) {
        throw "Next version exceeds the Windows identity package limit."
    }
    return ($parts -join ".")
}

if ($VerifyTag) {
    $version = ReadVersion
    AssertStable $version
    if ($VerifyTag -ne "v$version") { throw "Tag $VerifyTag does not match version $version." }
    Write-Host "Verified release $VerifyTag."
    exit 0
}

if ((Invoke-Git @("status", "--porcelain", "--untracked-files=normal"))) {
    throw "Working tree is not clean. Commit or stash all changes before releasing."
}
$branch = Invoke-Git @("branch", "--show-current")
if (-not $branch) { throw "Release from a branch, not a detached HEAD." }
$remote = Invoke-Git @("config", "--get", "branch.$branch.remote")
$remoteBranch = Invoke-Git @("config", "--get", "branch.$branch.merge")
if (-not $remote -or $remote -eq "." -or -not $remoteBranch.StartsWith("refs/heads/")) {
    throw "The current branch must track a remote branch."
}
$version = ReadVersion
AssertStable $version
$next = Bump $version $Increment
$tag = "v$next"

$cargoPath = Join-Path $root "Cargo.toml"
$cargo = Get-Content $cargoPath -Raw
$pattern = '(?m)^(\[package\]\s*\r?\nname = "era"\s*\r?\nversion = ")([^"]+)(")'
if (([regex]::Matches($cargo, $pattern)).Count -ne 1) { throw "Could not find exactly one version in Cargo.toml." }
$cargo = [regex]::Replace($cargo, $pattern, ('$1' + $next + '$3'), 1)
[IO.File]::WriteAllText($cargoPath, $cargo, [Text.UTF8Encoding]::new($false))

$lockPath = Join-Path $root "Cargo.lock"
$lock = Get-Content $lockPath -Raw
$lockPattern = '(?m)^(\[\[package\]\]\s*\r?\nname = "era"\s*\r?\nversion = ")([^"]+)(")'
if (([regex]::Matches($lock, $lockPattern)).Count -ne 1) { throw "Could not find exactly one version in Cargo.lock." }
$lock = [regex]::Replace($lock, $lockPattern, ('$1' + $next + '$3'), 1)
[IO.File]::WriteAllText($lockPath, $lock, [Text.UTF8Encoding]::new($false))

if (Invoke-Git @("tag", "--list", $tag)) { throw "Tag $tag already exists locally." }
$refs = (Invoke-Git @("ls-remote", "--refs", $remote, $remoteBranch, "refs/tags/$tag")) -split "`n" | Where-Object { $_ }
$remoteHead = ($refs | Where-Object { $_.EndsWith("`t$remoteBranch") }) -replace "`t.*$", ""
if ($remoteHead -ne (Invoke-Git @("rev-parse", "HEAD"))) {
    throw "The remote branch does not match HEAD. Synchronize and push your branch before releasing."
}
if ($refs | Where-Object { $_.EndsWith("`trefs/tags/$tag") }) { throw "Tag $tag already exists on $remote." }

Write-Host "Bumping $version to $next."
Invoke-Git @("add", "--", "Cargo.toml", "Cargo.lock")
Invoke-Git @("commit", "-m", "chore: release $tag")
Invoke-Git @("tag", "-a", $tag, "-m", "Release $tag")
Write-Host "Pushing $branch and $tag to $remote atomically."
Invoke-Git @("push", "--atomic", $remote, "HEAD:$remoteBranch", "refs/tags/${tag}:refs/tags/$tag")
Write-Host "Release $tag pushed. Check the Release workflow in GitHub Actions."

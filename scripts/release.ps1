<#
.SYNOPSIS
    Era's release helper: verifies version tags and cuts releases.

.EXAMPLE
    powershell -File scripts\release.ps1 --verify-tag v0.2.0
    powershell -File scripts\release.ps1 patch
#>
param(
    # Not positional: `release.ps1 patch` must bump, never verify.
    [string]$VerifyTag,
    [Parameter(Position = 0)]
    [ValidateSet("patch", "minor", "major")]
    [string]$Increment = "patch"
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot

# Not named "Git": a function with that name would shadow the git
# executable and recurse into itself (call depth overflow).
function Invoke-Git([string[]]$Arguments) {
    # Windows PowerShell 5.1 turns every native stderr line into an error
    # record that TERMINATES under $ErrorActionPreference = "Stop" — even
    # harmless git warnings (CRLF notices). Relax the preference for the
    # call, flatten the merged stream back into plain lines so stdout parsing
    # stays clean, and let only the exit code decide failure.
    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        $out = (& git @Arguments 2>&1 | ForEach-Object {
            if ($_ -is [System.Management.Automation.ErrorRecord]) { $_.Exception.Message } else { $_ }
        })
    } finally {
        $ErrorActionPreference = $prevEap
    }
    if ($LASTEXITCODE -ne 0) {
        $err = ($out | Where-Object { $_ } | Out-String).Trim()
        if (-not $err) { $err = "git $($Arguments -join ' ') failed (exit $LASTEXITCODE)." }
        throw $err
    }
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
# ${1}/${3} braces are required: '$1' + a digit would form '$10' et al, which
# .NET treats as a reference to a nonexistent group and substitutes LITERALLY
# (the 0.2.0 bump once rewrote the file starting with '$10.2.1"').
$cargo = [regex]::Replace($cargo, $pattern, ('${1}' + $next + '${3}'))
[IO.File]::WriteAllText($cargoPath, $cargo, [Text.UTF8Encoding]::new($false))
if ((ReadVersion) -ne $next) { throw "The Cargo.toml bump did not produce version $next; refusing to release." }

$lockPath = Join-Path $root "Cargo.lock"
$lock = Get-Content $lockPath -Raw
$lockPattern = '(?m)^(\[\[package\]\]\s*\r?\nname = "era"\s*\r?\nversion = ")([^"]+)(")'
if (([regex]::Matches($lock, $lockPattern)).Count -ne 1) { throw "Could not find exactly one version in Cargo.lock." }
$lock = [regex]::Replace($lock, $lockPattern, ('${1}' + $next + '${3}'))
[IO.File]::WriteAllText($lockPath, $lock, [Text.UTF8Encoding]::new($false))
$lockVersion = [regex]::Match([IO.File]::ReadAllText($lockPath), $lockPattern)
if (-not $lockVersion.Success -or $lockVersion.Groups[2].Value -ne $next) { throw "The Cargo.lock bump did not produce version $next; refusing to release." }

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

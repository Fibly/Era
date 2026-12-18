<#
.SYNOPSIS
    Era's installer build. Uses deploy (the sibling installer project) as a
    dependency: points it at a resolved app-pack that includes Era's FFmpeg
    runtime DLLs, builds it, and packages the result as the Era exe installer.

    The deploy source must be a sibling checkout of this repo (or set
    DEPLOY_DIR). Run deploy\scripts\setup-signing.ps1 once for signing
    materials; signing and the updater manifest are optional steps.

.PARAMETER Portable
    Builds a "portable" installer that does not include Windows package
    identity. This avoids all certificate trust changes but disables features
    like Graphics Capture.

.PARAMETER Sign
    Signs the installer exe with the code-signing certificate in the current
    user's certificate store. Requires a prior setup-signing run.

.PARAMETER Manifest
    Generates latest.json next to the installer for the updater. Signs the
    installer with the minisign updater key from TAURI_SIGNING_PRIVATE_KEY (or
    packaging\keys\<App>-update.key).

.PARAMETER Publish
    Creates the GitHub release (needs gh; implies -Sign -Manifest).

.EXAMPLE
    powershell -File packaging\build-installer.ps1
    powershell -File packaging\build-installer.ps1 -Sign -Manifest
#>
param(
    [switch]$Portable,
    [switch]$Sign,
    [switch]$Manifest,
    [switch]$Publish,
    [string]$Repo = "moonshift-studio/Era"
)

$ErrorActionPreference = "Stop"
if ($Publish) { $Sign = $true; $Manifest = $true }

$root = Split-Path -Parent $PSScriptRoot
$deployDir = if ($env:DEPLOY_DIR) { $env:DEPLOY_DIR } else { Join-Path (Split-Path -Parent $root) "deploy" }
$config = Join-Path $PSScriptRoot "app-pack.json"
if (-not (Test-Path (Join-Path $deployDir "package.json"))) {
    throw "deploy not found at $deployDir (set DEPLOY_DIR or clone it as a sibling)."
}

$cfg = Get-Content $config -Raw | ConvertFrom-Json
$cargoToml = Get-Content (Join-Path $root "Cargo.toml") -Raw
if ($cargoToml -notmatch '(?m)^\s*version\s*=\s*"([^"]+)"') { throw "Could not read the Era version from Cargo.toml." }
$version = $Matches[1]
$outDir = Join-Path $PSScriptRoot "dist"
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

if ($Portable) {
    Write-Host "==> Portable build: identity features disabled" -ForegroundColor Yellow
}
$setupSuffix = if ($Portable) { "portable-setup" } else { "setup" }
$setupExe = Join-Path $outDir "$($cfg.appName)_$version`_x64-$setupSuffix.exe"

Write-Host "==> 1/5 Building Era $version" -ForegroundColor Cyan
Push-Location $root
try {
    & (Join-Path $root "scripts/build-player.ps1")
    if ($LASTEXITCODE -ne 0) { throw "Era build failed" }
} finally { Pop-Location }

Write-Host "==> 2/5 Resolving FFmpeg runtime" -ForegroundColor Cyan
$vcpkgRoot = $env:VCPKG_ROOT
if (-not $vcpkgRoot) {
    $candidate = Join-Path $env:USERPROFILE "vcpkg"
    if (Test-Path -LiteralPath $candidate) { $vcpkgRoot = $candidate }
}
if (-not $vcpkgRoot -or -not (Test-Path -LiteralPath $vcpkgRoot)) {
    throw "vcpkg not found. Set VCPKG_ROOT to the FFmpeg install used to build Era."
}
$ffmpegBin = Join-Path $vcpkgRoot "installed\x64-windows\bin"
$ffmpegDlls = @(Get-ChildItem -LiteralPath $ffmpegBin -Filter "*.dll" -ErrorAction Stop |
    Where-Object { $_.Name -notmatch '^pkgconf' })
if ($ffmpegDlls.Count -eq 0) { throw "No FFmpeg DLLs found in $ffmpegBin." }

# The installer embeds its payload at build time, so hand deploy a resolved
# app-pack that also lists the FFmpeg DLLs Era links against at runtime.
$resolved = Get-Content $config -Raw | ConvertFrom-Json
foreach ($dll in $ffmpegDlls) {
    $resolved.payload += [pscustomobject]@{ path = $dll.FullName; name = $dll.Name }
}
if ($Portable) {
    $resolved.msixPath = ""
    $resolved.certPath = ""
}
$config = Join-Path $PSScriptRoot ".app-pack.resolved.json"
# Write without a BOM: deploy's build.rs parses this with serde_json, which
# rejects the UTF-8 BOM that Windows PowerShell's -Encoding UTF8 adds.
$resolvedJson = $resolved | ConvertTo-Json -Depth 10
[IO.File]::WriteAllText($config, $resolvedJson, [Text.UTF8Encoding]::new($false))
$cfg = $resolved
Write-Host "   Added $($ffmpegDlls.Count) FFmpeg DLLs from $ffmpegBin"

Write-Host "==> 3/5 Building identity package" -ForegroundColor Cyan
& (Join-Path $deployDir "scripts\make-identity-package.ps1") -Config $config

Write-Host "==> 4/5 Building the deploy installer" -ForegroundColor Cyan
$env:DEPLOY_APP_CONFIG = $config
Push-Location $deployDir
try {
    cmd /c "npm run tauri build -- --no-bundle"
    if ($LASTEXITCODE -ne 0) { throw "deploy build failed" }
} finally { Pop-Location }
Copy-Item (Join-Path $deployDir "src-tauri\target\release\deploy.exe") $setupExe -Force

Write-Host "==> 5/5 Packaging" -ForegroundColor Cyan
if ($Sign) {
    $kits = "C:\Program Files (x86)\Windows Kits\10\bin"
    $signtool = Get-ChildItem $kits -Filter "signtool.exe" -Recurse |
        Where-Object { $_.FullName -match "\\x64\\" } |
        Sort-Object FullName -Descending | Select-Object -First 1
    $certName = $cfg.identityPublisher -replace "^CN=", ""
    & $signtool.FullName sign /fd SHA256 /n $certName /s My $setupExe
    if ($LASTEXITCODE -ne 0) { throw "signing the installer failed" }
}

if ($Manifest) {
    $sigPath = "$setupExe.sig"
    if (Test-Path -LiteralPath $sigPath) { Remove-Item -LiteralPath $sigPath -Force }
    $keyFile = Join-Path $PSScriptRoot "keys\$($cfg.appName)-update.key"
    # Era is a plain cargo project with no npm workspace, so run the tauri
    # signer (it writes the minisign signature the updater verifies) from
    # deploy's node_modules, which step 4 already required.
    $tauri = Join-Path $deployDir "node_modules\.bin\tauri.cmd"
    if (-not (Test-Path -LiteralPath $tauri)) { throw "tauri CLI not found at $tauri (run npm ci in $deployDir first)." }
    Push-Location $deployDir
    try {
        if ($env:TAURI_SIGNING_PRIVATE_KEY) {
            & $tauri signer sign $setupExe
        } elseif (Test-Path -LiteralPath $keyFile) {
            & $tauri signer sign --private-key-path $keyFile $setupExe
        } else {
            throw "No updater signing key. Set TAURI_SIGNING_PRIVATE_KEY or run deploy\scripts\setup-signing.ps1."
        }
        if ($LASTEXITCODE -ne 0) { throw "updater signing failed" }
    } finally { Pop-Location }

    & (Join-Path $deployDir "scripts\make-release-manifest.ps1") `
        -Config $config `
        -Artifact $setupExe `
        -Signature $sigPath `
        -Version $version `
        -Repo $Repo

    # The manifest script writes with -Encoding UTF8 (BOM) under Windows
    # PowerShell; rewrite it without a BOM so the updater can parse it.
    $manifestPath = Join-Path $outDir "latest.json"
    $manifestJson = [IO.File]::ReadAllText($manifestPath)
    $manifestObj = $manifestJson | ConvertFrom-Json
    if ($manifestObj.version -ne $version -or -not $manifestObj.platforms.'windows-x86_64'.signature -or -not $manifestObj.platforms.'windows-x86_64'.url) {
        throw "Generated update manifest is incomplete or has the wrong version."
    }
    [IO.File]::WriteAllText($manifestPath, $manifestJson, [Text.UTF8Encoding]::new($false))
}

Write-Host ""
Write-Host "==> Installer ready: $setupExe" -ForegroundColor Green
if ($Publish) {
    gh release create "v$version" $setupExe "$setupExe.sig" (Join-Path $outDir "latest.json") --title "Era v$version" --generate-notes
    if ($LASTEXITCODE -ne 0) { throw "gh release create failed" }
    Write-Host "==> Published v$version" -ForegroundColor Green
}

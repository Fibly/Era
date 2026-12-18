# Use the distribution script when it also needs to prepare color management.
$distribution = Join-Path $PSScriptRoot 'build-player.ps1'
if (Test-Path -LiteralPath $distribution) {
    & $distribution
    return
}

$ErrorActionPreference = "Stop"
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $json = cargo metadata --locked --format-version 1 --filter-platform x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw "Could not resolve build dependencies." }
    $metadata = $json | ConvertFrom-Json
    $glass = & (Join-Path $PSScriptRoot 'prepare-glass.ps1') -Metadata $metadata
    $text = & (Join-Path $PSScriptRoot 'prepare-glass.ps1') -Metadata $metadata -Text
    $override = 'paths = ["{0}", "{1}"]' -f $glass.Replace('\','/'), $text.Replace('\','/')
    $configPath = Join-Path $glass 'optimized.toml'
    [IO.File]::WriteAllText($configPath, $override)
    cargo --config $configPath build --locked --release
    if ($LASTEXITCODE -ne 0) { throw 'Era build failed.' }
} finally { Pop-Location }

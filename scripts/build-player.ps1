# Build a release without shipping any OCIO profile. The upstream 0.3.1
# grading and LUT optimizers parse a built-in raw profile just to build a
# Range op. Range uses no color spaces or roles, so an empty Config suffices.
# Use a local Cargo path override, leaving the registry and lockfile intact.
param([switch]$Test)
$ErrorActionPreference = "Stop"
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $json = cargo metadata --locked --format-version 1 --filter-platform x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw "Could not resolve build dependencies." }
    $metadata = $json | ConvertFrom-Json
    $ocio = $metadata.packages | Where-Object name -eq 'ocio'
    if ($ocio.version -ne '0.3.1') { throw 'Review the raw profile workaround for this OCIO version.' }
    $source = Split-Path -Parent $ocio.manifest_path
    $target = Join-Path $metadata.target_directory 'ocio-external-only'
    if (-not (Test-Path -LiteralPath (Join-Path $target 'src/lib.rs'))) {
        New-Item -ItemType Directory -Force -Path $target | Out-Null
        Copy-Item -LiteralPath (Join-Path $source 'Cargo.toml') -Destination $target
        Copy-Item -LiteralPath (Join-Path $source 'src') -Destination $target -Recurse -Force
    }
    foreach ($file in 'src/ops/grading_primary.rs', 'src/ops/lut1d/mod.rs') {
        $destination = Join-Path $target $file
        $original = [IO.File]::ReadAllText((Join-Path $source $file))
        $updated = $original.Replace('Config::create_raw()', 'Config::new()')
        if ($original -eq $updated) { throw "Review OCIO range construction in $file." }
        if ([IO.File]::ReadAllText($destination) -ne $updated) {
            [IO.File]::WriteAllText($destination, $updated)
        }
    }
    # Include the optional graphics optimizations when they are available.
    $prepare = Join-Path $PSScriptRoot 'prepare-glass.ps1'
    if (Test-Path -LiteralPath $prepare) {
        $glass = & $prepare -Metadata $metadata
        $text = & $prepare -Metadata $metadata -Text
        $override = 'paths = ["{0}", "{1}", "{2}"]' -f $target.Replace('\','/'), $glass.Replace('\','/'), $text.Replace('\','/')
    } else {
        $override = 'paths = ["' + $target.Replace('\','/') + '"]'
    }
    $configPath = Join-Path $target 'external-only.toml'
    [IO.File]::WriteAllText($configPath, $override)
    if ($Test) {
        # Exercise the patched renderer and Windows first-picture code with
        # exactly the same dependency overrides as the installer.
        $previousFlags = $env:RUSTFLAGS
        try {
            $env:RUSTFLAGS = "$previousFlags --cfg era_stream_uploads"
            cargo --config $configPath test --locked --bin era -- --test-threads=1
            if ($LASTEXITCODE -ne 0) { throw 'Era tests failed.' }
        } finally { $env:RUSTFLAGS = $previousFlags }
        return
    }
    # The local renderer supports the initial picture and frame recycling.
    cargo --config $configPath rustc --locked --release --bin era -- --cfg era_stream_uploads
    if ($LASTEXITCODE -ne 0) { throw 'Era build failed.' }
    $player = Join-Path $metadata.target_directory 'release/era.exe'
    $bytes = [IO.File]::ReadAllBytes($player)
    if ([Text.Encoding]::ASCII.GetString($bytes) -match 'ocio_profile_version:\s*[12]') {
        throw 'An embedded OpenColorIO profile was found in the release executable.'
    }
} finally { Pop-Location }

# Prepare a private copy of the exact Cargo dependency used by the release.
# Changing a patch invalidates this copy without modifying the registry.
param([Parameter(Mandatory)] $Metadata)

$ErrorActionPreference = 'Stop'
$glass = $Metadata.packages | Where-Object name -eq 'rust-glass'
if ($glass.version -ne '0.4.0') {
    throw 'Review the rust-glass patches for this version before building.'
}
$source = Split-Path -Parent $glass.manifest_path
$patches = @('glass-startup.patch', 'glass-mips.patch')
$fingerprint = foreach ($name in $patches) {
    (Get-FileHash -LiteralPath (Join-Path $PSScriptRoot $name)).Hash
}
$stamp = (Get-FileHash -LiteralPath $PSCommandPath).Hash + ($fingerprint -join ',')
$dir = Join-Path $Metadata.target_directory 'era-glass'
$marker = Join-Path $dir '.applied'
if ((Test-Path -LiteralPath $marker) -and ([IO.File]::ReadAllText($marker) -eq $stamp)) {
    return $dir
}

New-Item -ItemType Directory -Force -Path $dir | Out-Null
[IO.File]::WriteAllText($marker, '')
foreach ($item in 'src', 'Cargo.toml', 'GUIDE.md', 'README.md', 'LICENSE-MIT', 'LICENSE-APACHE') {
    Copy-Item -LiteralPath (Join-Path $source $item) -Destination $dir -Recurse -Force
}
foreach ($name in $patches) {
    git -C $dir apply --no-index (Join-Path $PSScriptRoot $name)
    if ($LASTEXITCODE -ne 0) { throw "Could not apply $name to rust-glass." }
}
[IO.File]::WriteAllText($marker, $stamp)
return $dir

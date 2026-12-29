# Prepare a private copy of the exact Cargo dependency used by the release.
# Changing a patch invalidates this copy without modifying the registry.
param([Parameter(Mandatory)] $Metadata, [switch]$Text)

$ErrorActionPreference = 'Stop'
$files = @('src', 'Cargo.toml', 'README.md', 'LICENSE-MIT', 'LICENSE-APACHE')
if ($Text) {
    $package = 'cosmic-text'
    $version = '0.19.0'
    $folder = 'era-fonts'
    $patches = @('text-weights.patch')
} else {
    $package = 'rust-glass'
    $version = '0.4.0'
    $folder = 'era-glass'
    $files += 'GUIDE.md'
    $patches = @('glass-startup.patch', 'glass-mips.patch', 'glass-fonts.patch', 'glass-stream.patch', 'glass-overlap.patch', 'glass-picture.patch', 'glass-video.patch')
}
$dependency = @($Metadata.packages | Where-Object name -eq $package)
if ($dependency.Count -ne 1 -or $dependency[0].version -ne $version) {
    throw "Review the $package patches for this version before building."
}
$source = Split-Path -Parent $dependency[0].manifest_path
$fingerprint = foreach ($name in $patches) {
    (Get-FileHash -LiteralPath (Join-Path $PSScriptRoot $name)).Hash
}
$stamp = (Get-FileHash -LiteralPath $PSCommandPath).Hash + ($fingerprint -join ',')
$dir = Join-Path $Metadata.target_directory $folder
$marker = Join-Path $dir '.applied'
if ((Test-Path -LiteralPath $marker) -and ([IO.File]::ReadAllText($marker) -eq $stamp)) {
    return $dir
}

New-Item -ItemType Directory -Force -Path $dir | Out-Null
[IO.File]::WriteAllText($marker, '')
foreach ($item in $files) {
    Copy-Item -LiteralPath (Join-Path $source $item) -Destination $dir -Recurse -Force
}
foreach ($name in $patches) {
    git -C $dir apply --no-index (Join-Path $PSScriptRoot $name)
    if ($LASTEXITCODE -ne 0) { throw "Could not apply $name to $package." }
}
[IO.File]::WriteAllText($marker, $stamp)
return $dir

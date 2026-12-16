param(
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
$Root = $PSScriptRoot

function Write-Step($message) {
    Write-Host ""
    Write-Host "== $message" -ForegroundColor Cyan
}

function Write-Fail($message) {
    Write-Host "   ERROR: $message" -ForegroundColor Red
    exit 1
}

function Test-Command($name) {
    return [bool](Get-Command $name -ErrorAction SilentlyContinue)
}

Write-Host "Era dependency setup"
Write-Host "--------------------"

Write-Step "Checking the toolchain"
if (-not (Test-Command "cargo")) {
    Write-Fail "cargo is not installed or not on PATH. Install Rust from https://rustup.rs."
}
Write-Host "   $(& cargo --version)"

Write-Step "Checking sibling dependencies"
foreach ($sibling in @("Video Rendering Pipeline")) {
    $path = Join-Path (Split-Path $Root -Parent) $sibling
    if (-not (Test-Path -LiteralPath $path)) {
        Write-Fail "The sibling dependency '$sibling' is missing at $path (Era depends on it as a path crate)."
    }
    Write-Host "   $path"
}

Write-Step "Checking FFmpeg (vcpkg) and LLVM (bindgen)"
$vcpkgRoot = $env:VCPKG_ROOT
if (-not $vcpkgRoot) {
    $candidate = Join-Path $env:USERPROFILE "vcpkg"
    if (Test-Path -LiteralPath $candidate) { $vcpkgRoot = $candidate }
}
if (-not $vcpkgRoot -or -not (Test-Path -LiteralPath $vcpkgRoot)) {
    Write-Fail "vcpkg was not found. Install it (https://vcpkg.io) and set VCPKG_ROOT."
}
$pkgConfig = Join-Path $vcpkgRoot "installed\x64-windows\lib\pkgconfig"
if (-not (Test-Path -LiteralPath (Join-Path $pkgConfig "libavformat.pc"))) {
    Write-Fail "FFmpeg is not installed in vcpkg. Run: & `"$vcpkgRoot\vcpkg.exe`" install ffmpeg:x64-windows"
}
Write-Host "   vcpkg: $vcpkgRoot"
# ffmpeg-sys-next builds through bindgen, which needs libclang.
$libclang = "C:\Program Files\LLVM\bin\libclang.dll"
if (-not (Test-Path -LiteralPath $libclang) -and -not $env:LIBCLANG_PATH) {
    Write-Fail "libclang was not found. Install LLVM (winget install LLVM.LLVM) or set LIBCLANG_PATH."
}
Write-Host "   libclang: $(if (Test-Path -LiteralPath $libclang) { $libclang } else { $env:LIBCLANG_PATH })"

if (-not $SkipBuild) {
    Write-Step "Checking the Era build"
    $env:VCPKG_ROOT = $vcpkgRoot
    $env:PKG_CONFIG_PATH = "$pkgConfig;$($vcpkgRoot)\installed\x64-windows\debug\lib\pkgconfig"
    if (-not $env:LIBCLANG_PATH) { $env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin" }
    Push-Location $Root
    try {
        & cargo check
        if ($LASTEXITCODE -ne 0) {
            Write-Fail "cargo check failed. Check the FFmpeg and libclang prerequisites in the README."
        }
    }
    finally {
        Pop-Location
    }
}

Write-Host ""
Write-Host "Setup complete. Run Era with: cargo run --release" -ForegroundColor Green
Write-Host "Build the installer with:     powershell -File packaging\build-installer.ps1 -Sign -Manifest" -ForegroundColor Green

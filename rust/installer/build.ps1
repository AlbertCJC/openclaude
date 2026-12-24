# Builds oc-gui.exe (release) and packs it, with skills/ and the licenses, into
# OpenClaude-Setup.exe (NSIS).
# NSIS missing? `choco install nsis` (CI installs it the same way).
#   -NoBuild           reuse an already-built exe (CI signs the exe first)
#   -Exe <path>        pack this exe instead (the pull request check packs a debug build)
#   -Toolchain <name>  cargo toolchain override, e.g. stable-x86_64-pc-windows-gnu
param(
    [switch]$NoBuild,
    [string]$Exe,
    [string]$Toolchain
)
$ErrorActionPreference = 'Stop'

$rust = Split-Path -Parent $PSScriptRoot          # .../rust
$root = Split-Path -Parent $rust                  # repo root
$manifest = Join-Path $rust 'Cargo.toml'

if (-not $NoBuild -and -not $Exe) {
    $cargoArgs = @('build', '--manifest-path', $manifest, '-p', 'oc-gui', '--release')
    if ($Toolchain) { $cargoArgs = @("+$Toolchain") + $cargoArgs }
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

if (-not $Exe) {
    # Let cargo resolve the target dir (honors CARGO_TARGET_DIR) instead of guessing.
    $meta = & cargo metadata --manifest-path $manifest --format-version 1 --no-deps | ConvertFrom-Json
    $Exe = Join-Path $meta.target_directory 'release\oc-gui.exe'
}
if (-not (Test-Path $Exe)) { throw "missing $Exe - build it first (same -Toolchain/CARGO_TARGET_DIR)" }
$exePath = (Resolve-Path $Exe).Path

$makensis = Get-Command makensis -ErrorAction SilentlyContinue
if (-not $makensis) {
    $pf86 = ${env:ProgramFiles(x86)}
    $fallback = if ($pf86) { Join-Path $pf86 'NSIS\makensis.exe' } else { $null }
    if ($fallback -and (Test-Path $fallback)) { $makensis = $fallback }
    else { throw "makensis not found - install NSIS: choco install nsis" }
}

$version = (Get-Content (Join-Path $root 'package.json') -Raw | ConvertFrom-Json).version
Push-Location $PSScriptRoot                        # Icon/OutFile paths are script-relative
try {
    & $makensis "/DVERSION=$version" "/DOC_GUI_EXE=$exePath" "/DROOT=$root" 'openclaude.nsi'
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
finally { Pop-Location }

Write-Host "installer: $(Join-Path $PSScriptRoot 'OpenClaude-Setup.exe')"

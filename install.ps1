# Usage: irm https://raw.githubusercontent.com/AlbertCJC/openclaude/main/install.ps1 | iex
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'  # Invoke-WebRequest is very slow with the progress bar on

$release = Invoke-RestMethod 'https://api.github.com/repos/AlbertCJC/openclaude/releases/latest'
$asset = $release.assets | Where-Object { $_.name -like '*Setup*.exe' } | Select-Object -First 1
if (-not $asset) { Write-Host "No Windows installer found in $($release.tag_name)." -ForegroundColor Red; return }

$exe = Join-Path $env:TEMP $asset.name
Write-Host "Downloading OpenClaude $($release.tag_name)..."
Invoke-WebRequest $asset.browser_download_url -OutFile $exe

Write-Host 'Installing...'
$p = Start-Process $exe -ArgumentList '/S' -Wait -PassThru
Remove-Item $exe -ErrorAction SilentlyContinue
if ($p.ExitCode -eq 2) { Write-Host 'OpenClaude is open. Close it (tray icon > Quit), then run this again.' -ForegroundColor Red; return }
if ($p.ExitCode -eq 3) { Write-Host 'Setup could not write to its folder. Restart Windows or run Setup yourself and choose another folder.' -ForegroundColor Red; return }
if ($p.ExitCode -ne 0) { Write-Host "Installer failed (exit $($p.ExitCode))." -ForegroundColor Red; return }

Write-Host "`nOpenClaude $($release.tag_name) installed. Start it from the Start menu." -ForegroundColor Green

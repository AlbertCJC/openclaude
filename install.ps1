# Usage: irm https://raw.githubusercontent.com/AlbertCJC/openclaude/main/install.ps1 | iex
$ErrorActionPreference = 'Stop'

if (-not (Get-Command node -ErrorAction SilentlyContinue)) {
  Write-Host 'Node.js 20+ is required. Install it from https://nodejs.org and run this again.' -ForegroundColor Red
  return
}
$major = [int]((node --version).TrimStart('v').Split('.')[0])
if ($major -lt 20) {
  Write-Host "Node.js 20+ is required (found $(node --version)). Update from https://nodejs.org" -ForegroundColor Red
  return
}

npm install -g @albertcjc/openclaude
if ($LASTEXITCODE -ne 0) { Write-Host 'npm install failed.' -ForegroundColor Red; return }

Write-Host "`nOpenClaude installed. Start it from cmd with:  openclaude" -ForegroundColor Green

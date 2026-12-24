# Installs, upgrades and uninstalls a built Setup the way people do, and fails
# if anything is missing or left behind. For CI: it changes the current user's
# Start menu and startup entry, so don't run it where OpenClaude is in use.
#   powershell -File smoke.ps1 -Setup OpenClaude-Setup.exe
param([Parameter(Mandatory)][string]$Setup)
$ErrorActionPreference = 'Stop'

$Setup = (Resolve-Path $Setup).Path
# LOCALAPPDATA, not TEMP: CI's TEMP is a short path (RUNNER~1), which shortcuts expand.
$work = Join-Path $env:LOCALAPPDATA "oc-smoke-$PID"
$dir = Join-Path $work "Open Claude's Test"
$exe = Join-Path $dir 'OpenClaude.exe'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$link = Join-Path ([Environment]::GetFolderPath('Programs')) 'OpenClaude\OpenClaude.lnk'

if (Get-ItemProperty $runKey -Name OpenClaude -ErrorAction SilentlyContinue) {
    throw 'OpenClaude is set to start with Windows here; run this on a clean machine.'
}
if (Get-Process OpenClaude, oc-gui -ErrorAction SilentlyContinue) { throw 'OpenClaude is running.' }

function Assert($ok, $what) {
    if (-not $ok) { throw "FAILED: $what" }
    Write-Host "ok   $what"
}
function Install {
    # /D must come last and unquoted, even with spaces.
    $p = Start-Process $Setup -ArgumentList "/S /D=$dir" -PassThru -Wait
    $p.ExitCode
}
function RunValue { (Get-ItemProperty $runKey -Name OpenClaude -ErrorAction SilentlyContinue).OpenClaude }
function WaitFor($seconds, [scriptblock]$cond) {
    for ($i = 0; $i -lt $seconds * 4; $i++) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 250 }
    return $false
}

New-Item -ItemType Directory -Force $dir | Out-Null
$env:OPENCLAUDE_DATA = Join-Path $work 'data'
New-Item -ItemType Directory $env:OPENCLAUDE_DATA | Out-Null
Set-Content (Join-Path $env:OPENCLAUDE_DATA 'marker') 'mine'

# Two stand-ins for a running app: one closes when asked, one refuses.
function BuildApp($name, $path, $onClosing) {
    Add-Type -OutputType WindowsApplication -ReferencedAssemblies System, System.Drawing, System.Windows.Forms -OutputAssembly $path -TypeDefinition @"
public class $name { [System.STAThread] public static void Main() {
  var f = new System.Windows.Forms.Form { Text = "stand-in" };
  $onClosing
  System.Windows.Forms.Application.Run(f); } }
"@
}

try {
    # An older version is installed, open, and starts with Windows.
    $old = Join-Path $dir 'oc-gui.exe'
    BuildApp 'Polite' $old ''
    New-ItemProperty $runKey -Name OpenClaude -Value "`"$old`"" -Force | Out-Null
    $app = Start-Process $old -PassThru
    Assert (WaitFor 20 { $app.Refresh(); $app.MainWindowHandle -ne 0 }) 'the older app is open'

    Assert ((Install) -eq 0) 'installs over an open older version'
    Assert ($app.WaitForExit(1000)) 'the older app was closed'
    Assert (Test-Path $exe) 'OpenClaude.exe is there'
    $version = (Get-Content (Join-Path $PSScriptRoot '..\..\package.json') -Raw | ConvertFrom-Json).version
    Assert ((Get-Item $exe).VersionInfo.ProductVersion -eq $version) "OpenClaude.exe says version $version"
    Assert (-not (Test-Path $old)) 'oc-gui.exe is gone'
    foreach ($f in 'openclaude-resources\skills\init\SKILL.md', 'openclaude-resources\LICENSE', 'openclaude-resources\THIRD_PARTY_NOTICES.md') {
        Assert (Test-Path (Join-Path $dir $f)) "$f is there"
    }
    Assert ((RunValue) -eq "`"$exe`"") 'the startup entry points at the new program'
    $s = (New-Object -ComObject WScript.Shell).CreateShortcut($link)
    Assert ($s.TargetPath -eq $exe) "the shortcut opens it ($($s.TargetPath))"
    Assert ($s.WorkingDirectory -eq $env:USERPROFILE) "the shortcut starts in the home folder ($($s.WorkingDirectory))"
    Assert (-not (Get-Process OpenClaude -ErrorAction SilentlyContinue)) 'a silent install launches nothing'

    # Files that aren't ours are never touched.
    Set-Content (Join-Path $dir 'LICENSE') 'mine'

    # Skills are replaced, and startup stays off once it is off.
    New-Item -ItemType Directory (Join-Path $dir 'openclaude-resources\skills\stale') | Out-Null
    Remove-ItemProperty $runKey -Name OpenClaude
    Assert ((Install) -eq 0) 'installs over itself'
    Assert (-not (Test-Path (Join-Path $dir 'openclaude-resources\skills\stale'))) 'old skills are gone'
    Assert ($null -eq (RunValue)) 'startup stays off'

    # An app that won't close is left alone, and Setup says so.
    $busyDir = Join-Path $work 'busy'
    New-Item -ItemType Directory $busyDir | Out-Null
    BuildApp 'Stubborn' (Join-Path $busyDir 'OpenClaude.exe') 'f.FormClosing += (s, e) => { e.Cancel = true; };'
    $busy = Start-Process (Join-Path $busyDir 'OpenClaude.exe') -PassThru
    Assert (WaitFor 20 { $busy.Refresh(); $busy.MainWindowHandle -ne 0 }) 'an app that refuses to close is open'
    Assert ((Install) -eq 2) 'Setup gives up with exit code 2'
    Assert (-not $busy.HasExited) 'the app was not forced to close'
    Stop-Process $busy
    $busy.WaitForExit()

    Start-Process (Join-Path $dir 'Uninstall.exe') -ArgumentList '/S' -Wait
    # The uninstaller carries on from a copy of itself.
    $left = { (Get-ChildItem $dir -Name) -join ',' }
    Assert (WaitFor 30 { (& $left) -eq 'LICENSE' }) "uninstalling removes only its own files (left: $(& $left))"
    Assert ((Get-Content (Join-Path $dir 'LICENSE')) -eq 'mine') 'a file of the same name was not replaced'
    Assert (WaitFor 10 { -not (Test-Path $link) }) 'uninstalling removes the shortcut'
    Assert (Test-Path (Join-Path $env:OPENCLAUDE_DATA 'marker')) 'chats and settings are kept'
    Write-Host 'installer ok'
}
finally {
    Get-Process OpenClaude, oc-gui -ErrorAction SilentlyContinue | Stop-Process -Force
    Remove-ItemProperty $runKey -Name OpenClaude -ErrorAction SilentlyContinue
    Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
}

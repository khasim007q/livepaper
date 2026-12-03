<#
.SYNOPSIS
    Builds Livepaper and installs it for the current user.

.DESCRIPTION
    1. Builds livepaper.exe (release).
    2. Copies it to %LOCALAPPDATA%\Programs\Livepaper (no admin rights needed),
       closing a running copy first.
    3. Creates a "Livepaper" shortcut on the desktop.
    4. Turns "Start with Windows" on or off (asks unless -Startup is given).
       This can be changed later from the tray menu.
    5. Starts Livepaper.

.EXAMPLE
    .\install.ps1
    Asks whether Livepaper should start with Windows.

.EXAMPLE
    .\install.ps1 -Startup Enable

.EXAMPLE
    .\install.ps1 -Uninstall
    Closes Livepaper, removes the startup entry, the shortcuts and the installed exe.
    Your settings in %APPDATA%\Livepaper are kept.
#>
[CmdletBinding()]
param(
    [ValidateSet('Ask', 'Enable', 'Disable')]
    [string]$Startup = 'Ask',
    # Install the exe already in target\release instead of building it.
    [switch]$NoBuild,
    # Don't start Livepaper at the end.
    [switch]$NoLaunch,
    [switch]$Uninstall
)

$ErrorActionPreference = 'Stop'
$InstallDir = Join-Path $env:LOCALAPPDATA 'Programs\Livepaper'
$Exe = Join-Path $InstallDir 'livepaper.exe'
$DesktopLink = Join-Path ([Environment]::GetFolderPath('Desktop')) 'Livepaper.lnk'
$StartMenuLink = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Livepaper.lnk'

Add-Type -Namespace Livepaper -Name Win32 -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindow(string cls, string name);
[DllImport("user32.dll")] public static extern IntPtr SendMessageTimeout(IntPtr h, uint msg, IntPtr w, IntPtr l, uint flags, uint ms, out IntPtr result);
[DllImport("shell32.dll", CharSet = CharSet.Unicode)] public static extern void SHChangeNotify(int id, uint flags, string a, IntPtr b);
'@

function Update-ShellIcons([string[]]$Paths) {
    # Explorer keeps icons in memory by file path; after replacing the exe it would
    # keep showing the old icon. Tell it these files changed, then that icons in
    # general may have, so it reloads them.
    foreach ($p in $Paths) { [Livepaper.Win32]::SHChangeNotify(0x2000, 0x0005, $p, [IntPtr]::Zero) } # SHCNE_UPDATEITEM, SHCNF_PATHW
    [Livepaper.Win32]::SHChangeNotify(0x08000000, 0x1000, $null, [IntPtr]::Zero) # SHCNE_ASSOCCHANGED, SHCNF_FLUSH
}

function Stop-Livepaper {
    # Ask the running copy to quit the way Windows does at sign-out: it restores
    # the normal wallpaper and removes its tray icon.
    $h = [Livepaper.Win32]::FindWindow('Livepaper.Hidden', [NullString]::Value)
    if ($h -ne [IntPtr]::Zero) {
        $r = [IntPtr]::Zero
        [void][Livepaper.Win32]::SendMessageTimeout($h, 0x11, [IntPtr]::Zero, [IntPtr]::Zero, 2, 3000, [ref]$r) # WM_QUERYENDSESSION
        [void][Livepaper.Win32]::SendMessageTimeout($h, 0x16, [IntPtr]1, [IntPtr]::Zero, 2, 3000, [ref]$r)     # WM_ENDSESSION
    }
    Get-Process livepaper -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $Exe } | ForEach-Object {
        if (-not $_.WaitForExit(5000)) { Stop-Process -Id $_.Id -Force }
    }
}

function Set-Startup([bool]$On) {
    $arg = if ($On) { 'on' } else { 'off' }
    $p = Start-Process -FilePath $Exe -ArgumentList '--autostart', $arg -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "Couldn't turn Start with Windows $arg (exit code $($p.ExitCode))." }
}

if ($Uninstall) {
    Stop-Livepaper
    if (Test-Path $Exe) { Set-Startup $false }
    Remove-Item $DesktopLink, $StartMenuLink -ErrorAction SilentlyContinue
    Remove-Item $InstallDir -Recurse -Force -ErrorAction SilentlyContinue
    Write-Host 'Livepaper removed. Your settings are still in %APPDATA%\Livepaper.'
    return
}

# 1. Build
$Built = Join-Path $PSScriptRoot 'target\release\livepaper.exe'
if (-not $NoBuild) {
    Write-Host 'Building livepaper.exe (release)...'
    # cargo writes progress to stderr; when that is redirected, Windows PowerShell
    # turns each line into an error, so only the exit code decides here.
    $ErrorActionPreference = 'Continue'
    cargo build --release -p livepaper --manifest-path (Join-Path $PSScriptRoot 'Cargo.toml') 2>&1 | ForEach-Object { "$_" }
    $ErrorActionPreference = 'Stop'
    if ($LASTEXITCODE -ne 0) { throw 'Build failed.' }
}
if (-not (Test-Path $Built)) { throw "No exe at $Built. Run without -NoBuild." }

# 2. Install
Stop-Livepaper
New-Item -ItemType Directory -Force $InstallDir | Out-Null
Copy-Item $Built $Exe -Force
Write-Host "Installed $Exe"

# 3. Desktop shortcut
$shell = New-Object -ComObject WScript.Shell
$link = $shell.CreateShortcut($DesktopLink)
$link.TargetPath = $Exe
$link.WorkingDirectory = $InstallDir
$link.Description = 'Live video wallpaper'
$link.IconLocation = "$Exe,0"
$link.Save()
Update-ShellIcons @($Exe, $DesktopLink)
Write-Host "Created desktop shortcut $DesktopLink"

# 4. Start with Windows
if ($Startup -eq 'Ask') {
    do { $answer = (Read-Host 'Start Livepaper when Windows starts? [Y/N]').Trim().ToUpper() } until ($answer -in 'Y', 'N')
    $Startup = if ($answer -eq 'Y') { 'Enable' } else { 'Disable' }
}
Set-Startup ($Startup -eq 'Enable')
Write-Host "Start with Windows: $(if ($Startup -eq 'Enable') { 'on' } else { 'off' }) (change it any time from the tray menu)"

# 5. Launch
if (-not $NoLaunch) {
    Start-Process -FilePath $Exe -WorkingDirectory $InstallDir
    Write-Host 'Livepaper is running: look for its icon in the tray (it may be under the ^ arrow).'
}

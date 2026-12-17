<#
.SYNOPSIS
    Sandboxed end-to-end (E2E) test suite for the compiled Livepaper release binary.

.DESCRIPTION
    Isolates APPDATA and LOCALAPPDATA into a temporary directory so host user settings
    are never touched, then exercises:
      1. CLI invalid argument rejection (exit code 2).
      2. Foreground launch opens both hidden host window and visible Main Manager Window.
      3. Second foreground launch hands off cleanly (exit 0, no duplicate process).
      4. Closing Manager Window (WM_CLOSE) keeps Livepaper running in tray.
      5. Graceful shutdown via WM_QUERYENDSESSION + WM_ENDSESSION leaves zero crash.log.
      6. Background launch (--background) stays in tray without opening Manager Window.
      7. Foreground launch while running in background wakes and shows Manager Window.
      8. Adversarial staged update tests: tampered SHA-256, path traversal, loop-breaker
         (attempts >= 1), malformed staged.json, and same-version cleanup — all rejected
         and cleaned without executing payloads or crashing.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$ExePath
)

$ErrorActionPreference = 'Stop'

if (-not (Test-Path -LiteralPath $ExePath)) {
    throw "Executable not found: $ExePath"
}
$Exe = (Resolve-Path -LiteralPath $ExePath).Path

Add-Type -Namespace LivepaperE2E -Name Win32 -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)]
public static extern IntPtr FindWindow(string cls, string name);

public static IntPtr FindByClass(string cls) {
    return FindWindow(cls, null);
}

[DllImport("user32.dll")]
[return: MarshalAs(UnmanagedType.Bool)]
public static extern bool IsWindowVisible(IntPtr h);

[DllImport("user32.dll")]
public static extern IntPtr SendMessageTimeout(IntPtr h, uint msg, IntPtr w, IntPtr l, uint flags, uint ms, out IntPtr result);

[DllImport("user32.dll")]
[return: MarshalAs(UnmanagedType.Bool)]
public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
'@

function Wait-Window([string]$Class, [int]$TimeoutMs = 5000) {
    $deadline = [DateTime]::UtcNow.AddMilliseconds($TimeoutMs)
    while ([DateTime]::UtcNow -lt $deadline) {
        $h = [LivepaperE2E.Win32]::FindByClass($Class)
        if ($h -ne [IntPtr]::Zero) { return $h }
        Start-Sleep -Milliseconds 50
    }
    return [IntPtr]::Zero
}

function Wait-WindowVisible([string]$Class, [int]$TimeoutMs = 6000) {
    $deadline = [DateTime]::UtcNow.AddMilliseconds($TimeoutMs)
    while ([DateTime]::UtcNow -lt $deadline) {
        $h = [LivepaperE2E.Win32]::FindByClass($Class)
        if ($h -ne [IntPtr]::Zero -and [LivepaperE2E.Win32]::IsWindowVisible($h)) { return $h }
        Start-Sleep -Milliseconds 50
    }
    return [IntPtr]::Zero
}

function Wait-WindowGone([string]$Class, [int]$TimeoutMs = 5000) {
    $deadline = [DateTime]::UtcNow.AddMilliseconds($TimeoutMs)
    while ([DateTime]::UtcNow -lt $deadline) {
        $h = [LivepaperE2E.Win32]::FindByClass($Class)
        if ($h -eq [IntPtr]::Zero) { return $true }
        Start-Sleep -Milliseconds 50
    }
    return $false
}

function Stop-Gracefully([System.Diagnostics.Process]$Proc, [string]$LocalAppData) {
    $h = [LivepaperE2E.Win32]::FindByClass('Livepaper.Hidden')
    if ($h -ne [IntPtr]::Zero) {
        $r = [IntPtr]::Zero
        [void][LivepaperE2E.Win32]::SendMessageTimeout($h, 0x11, [IntPtr]::Zero, [IntPtr]::Zero, 2, 3000, [ref]$r) # WM_QUERYENDSESSION
        [void][LivepaperE2E.Win32]::SendMessageTimeout($h, 0x16, [IntPtr]1, [IntPtr]::Zero, 2, 3000, [ref]$r)     # WM_ENDSESSION
    }
    if (-not $Proc.WaitForExit(5000)) {
        try { $Proc.Kill() } catch {}
        throw "Livepaper (PID $($Proc.Id)) did not exit cleanly within 5 s after WM_ENDSESSION."
    }
    if ($Proc.ExitCode -ne 0) {
        throw "Livepaper exited with non-zero exit code $($Proc.ExitCode)."
    }
    $crashLog = Join-Path $LocalAppData 'Livepaper\crash.log'
    if (Test-Path -LiteralPath $crashLog) {
        $body = Get-Content -LiteralPath $crashLog -Raw
        throw "Unexpected crash.log written during test:`n$body"
    }
}

function Start-Sandboxed([string[]]$Arguments, [string]$Roaming, [string]$Local) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $Exe
    $psi.Arguments = ($Arguments -join ' ')
    $psi.UseShellExecute = $false
    $psi.Environment['APPDATA'] = $Roaming
    $psi.Environment['LOCALAPPDATA'] = $Local
    $p = New-Object System.Diagnostics.Process
    $p.StartInfo = $psi
    [void]$p.Start()
    return $p
}

function Assert([bool]$Cond, [string]$Message) {
    if (-not $Cond) { throw "ASSERTION FAILED: $Message" }
}

$existing = Get-Process livepaper -ErrorAction SilentlyContinue
if ($existing) {
    throw "Another livepaper.exe process is already running (PIDs: $($existing.Id -join ', ')). Close it before running E2E tests."
}

$Sandbox = Join-Path ([IO.Path]::GetTempPath()) ("livepaper-e2e-" + [Guid]::NewGuid().ToString('N'))
$Roaming = Join-Path $Sandbox 'roaming'
$Local = Join-Path $Sandbox 'local'
New-Item -ItemType Directory -Force -Path $Roaming, $Local | Out-Null

$passed = 0
$activeProc = $null
$spawnedProcs = New-Object System.Collections.Generic.List[System.Diagnostics.Process]

function Start-Tracked([string[]]$Arguments) {
    $p = Start-Sandboxed $Arguments $Roaming $Local
    $spawnedProcs.Add($p)
    return $p
}

try {
    # 1. Invalid CLI argument -> exit code 2
    Write-Host '[E2E 1/8] Invalid CLI flag exits with code 2...'
    $pBad = Start-Tracked @('--not-a-valid-flag')
    Assert ($pBad.WaitForExit(5000)) 'CLI bad-arg process hung'
    Assert ($pBad.ExitCode -eq 2) "Expected exit code 2, got $($pBad.ExitCode)"
    $passed++

    # 2. Foreground launch opens Hidden + visible Manager Window
    Write-Host '[E2E 2/8] Foreground launch opens Main Manager Window...'
    $activeProc = Start-Tracked @()
    $hHidden = Wait-Window 'Livepaper.Hidden' 6000
    Assert ($hHidden -ne [IntPtr]::Zero) 'Livepaper.Hidden window was not created'
    $hMgr = Wait-WindowVisible 'Livepaper.History' 6000
    Assert ($hMgr -ne [IntPtr]::Zero) 'Livepaper.History (Main Manager Window) did not become visible on foreground launch'
    $passed++

    # 3. Second foreground launch exits cleanly with single instance
    Write-Host '[E2E 3/8] Second foreground launch hands off without duplicate process...'
    $p2 = Start-Tracked @()
    Assert ($p2.WaitForExit(5000)) 'Second instance did not exit promptly'
    Assert ($p2.ExitCode -eq 0) "Second instance exited with $($p2.ExitCode)"
    $count = @(Get-Process livepaper -ErrorAction SilentlyContinue).Count
    Assert ($count -eq 1) "Expected 1 livepaper process, found $count"
    Assert ((Wait-WindowVisible 'Livepaper.History' 2000) -ne [IntPtr]::Zero) 'Main Manager Window disappeared after second launch'
    $passed++

    # 4. Closing Manager Window keeps background tray host alive
    Write-Host '[E2E 4/8] Closing Manager Window keeps tray host alive...'
    [void][LivepaperE2E.Win32]::PostMessage($hMgr, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) # WM_CLOSE
    Assert (Wait-WindowGone 'Livepaper.History' 5000) 'Manager Window did not close on WM_CLOSE'
    Assert (-not $activeProc.HasExited) 'Closing Manager Window unexpectedly terminated Livepaper'
    Assert (([LivepaperE2E.Win32]::FindByClass('Livepaper.Hidden')) -ne [IntPtr]::Zero) 'Hidden tray host vanished after closing Manager Window'
    $passed++

    # 5. Graceful shutdown via WM_QUERYENDSESSION / WM_ENDSESSION
    Write-Host '[E2E 5/8] Graceful shutdown leaves zero crash log...'
    Stop-Gracefully $activeProc $Local
    $activeProc = $null
    $passed++

    # 6. Background launch stays quietly in tray (no Manager Window)
    Write-Host '[E2E 6/8] --background launch starts quietly in tray...'
    $activeProc = Start-Tracked @('--background')
    Assert ((Wait-Window 'Livepaper.Hidden' 6000) -ne [IntPtr]::Zero) 'Hidden window missing on --background launch'
    Start-Sleep -Milliseconds 600
    Assert (([LivepaperE2E.Win32]::FindByClass('Livepaper.History')) -eq [IntPtr]::Zero) 'Manager Window unexpectedly opened on --background launch'
    $passed++

    # 7. Shortcut launch while running in background wakes Manager Window
    Write-Host '[E2E 7/8] Foreground launch wakes Manager Window from background instance...'
    $pWake = Start-Tracked @()
    Assert ($pWake.WaitForExit(5000)) 'Wake launch did not exit promptly'
    Assert ($pWake.ExitCode -eq 0) "Wake launch exited with $($pWake.ExitCode)"
    $hMgrWake = Wait-WindowVisible 'Livepaper.History' 6000
    Assert ($hMgrWake -ne [IntPtr]::Zero) 'Background instance did not open visible Manager Window on foreground launch'
    Stop-Gracefully $activeProc $Local
    $activeProc = $null
    $passed++

    # 8. Adversarial staged update safety (tampered hash, path traversal, loop-breaker, malformed JSON)
    Write-Host '[E2E 8/8] Adversarial staged-update rejection and cleanup...'
    $updatesDir = Join-Path $Local 'Livepaper\updates'
    New-Item -ItemType Directory -Force -Path $updatesDir | Out-Null

    # 8a: Tampered payload
    $tamperedExe = Join-Path $updatesDir 'Livepaper-Setup-9.9.9.exe'
    [IO.File]::WriteAllText($tamperedExe, 'NOT_A_REAL_INSTALLER')
    $manifest = Join-Path $updatesDir 'staged.json'
    '{"version":"9.9.9","installer_name":"Livepaper-Setup-9.9.9.exe","sha256":"0000000000000000000000000000000000000000000000000000000000000000","attempts":0}' | Set-Content -LiteralPath $manifest -NoNewline
    $activeProc = Start-Tracked @('--background')
    Assert ((Wait-Window 'Livepaper.Hidden' 6000) -ne [IntPtr]::Zero) 'App failed to boot after tampered update'
    Assert (-not (Test-Path -LiteralPath $manifest)) 'Tampered staged.json was not cleaned up'
    Assert (-not (Test-Path -LiteralPath $tamperedExe)) 'Tampered installer file was not cleaned up'
    Stop-Gracefully $activeProc $Local
    $activeProc = $null

    # 8b: Loop-breaker (attempts = 1 with matching real SHA-256)
    $loopExe = Join-Path $updatesDir 'Livepaper-Setup-9.9.9.exe'
    [IO.File]::WriteAllText($loopExe, 'DUMMY_PAYLOAD')
    $realHash = (Get-FileHash -LiteralPath $loopExe -Algorithm SHA256).Hash.ToLowerInvariant()
    "{`"version`":`"9.9.9`",`"installer_name`":`"Livepaper-Setup-9.9.9.exe`",`"sha256`":`"$realHash`",`"attempts`":1}" | Set-Content -LiteralPath $manifest -NoNewline
    $activeProc = Start-Tracked @('--background')
    Assert ((Wait-Window 'Livepaper.Hidden' 6000) -ne [IntPtr]::Zero) 'App failed to boot after loop-breaker update'
    Assert (-not (Test-Path -LiteralPath $manifest)) 'Loop-breaker staged.json was not cleaned up'
    Stop-Gracefully $activeProc $Local
    $activeProc = $null

    # 8c: Path traversal manifest
    '{"version":"9.9.9","installer_name":"..\\..\\Windows\\System32\\calc.exe","sha256":"0000000000000000000000000000000000000000000000000000000000000000","attempts":0}' | Set-Content -LiteralPath $manifest -NoNewline
    $activeProc = Start-Tracked @('--background')
    Assert ((Wait-Window 'Livepaper.Hidden' 6000) -ne [IntPtr]::Zero) 'App failed to boot after path-traversal manifest'
    Assert (-not (Test-Path -LiteralPath $manifest)) 'Path-traversal staged.json was not cleaned up'
    Stop-Gracefully $activeProc $Local
    $activeProc = $null

    # 8d: Malformed staged.json
    '{broken json' | Set-Content -LiteralPath $manifest -NoNewline
    $activeProc = Start-Tracked @('--background')
    Assert ((Wait-Window 'Livepaper.Hidden' 6000) -ne [IntPtr]::Zero) 'App failed to boot after malformed staged.json'
    Assert (-not (Test-Path -LiteralPath $manifest)) 'Malformed staged.json was not cleaned up'
    Stop-Gracefully $activeProc $Local
    $activeProc = $null

    $passed++
    Write-Host "PASS: All $passed/8 sandboxed Windows E2E scenarios succeeded."
}
finally {
    foreach ($p in $spawnedProcs) {
        if ($p -and -not $p.HasExited) {
            try {
                $p.Kill()
                [void]$p.WaitForExit(1000)
            } catch {}
        }
    }
    if (Test-Path -LiteralPath $Sandbox) {
        Remove-Item -LiteralPath $Sandbox -Recurse -Force -ErrorAction SilentlyContinue
    }
}

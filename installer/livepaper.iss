; Livepaper Per-User Windows Installer (Inno Setup 6)
;
; Builds a zero-UAC, per-user installer for Windows 11/10 x64:
;   iscc /DMyAppVersion=0.2.0 installer\livepaper.iss
;
; Silent auto-update modes supported:
;   /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS /SP- /BACKGROUND
;     -> updates silently and relaunches livepaper.exe --background
;   /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS /SP- /LAUNCH
;     -> updates silently and relaunches livepaper.exe (opens Manager Window)

#ifndef MyAppVersion
  #define MyAppVersion "0.2.1"
#endif

#define MyAppName "Livepaper"
#define MyAppPublisher "Livepaper"
#define MyAppURL "https://github.com/khasim007q/livepaper"
#define MyAppExeName "livepaper.exe"

[Setup]
AppId={{7B4E2A91-4F3C-4D8E-9C1A-6E2B8D5F1A04}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
DefaultDirName={localappdata}\Programs\{#MyAppName}
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
SetupIconFile=livepaper.ico
OutputDir=..\dist
OutputBaseFilename=Livepaper-Setup-{#MyAppVersion}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
DisableProgramGroupPage=yes
DisableReadyPage=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "autostart"; Description: "Start Livepaper automatically when Windows starts"; GroupDescription: "Startup:"

[Files]
Source: "..\target\release\livepaper.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\livepaper-analyze.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; IconFilename: "{app}\{#MyAppExeName}"; IconIndex: 0; Comment: "Live video wallpaper"
Name: "{userdesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; IconFilename: "{app}\{#MyAppExeName}"; IconIndex: 0; Comment: "Live video wallpaper"; Tasks: desktopicon

[Run]
; Sync the chosen "Start with Windows" state into both HKCU\...\Run and config.toml
; before any post-install launch (skipped on silent upgrades over an existing install).
Filename: "{app}\{#MyAppExeName}"; Parameters: "--autostart on"; WorkingDir: "{app}"; Flags: runhidden waituntilterminated; Tasks: autostart; Check: ShouldApplyAutostartChoice
Filename: "{app}\{#MyAppExeName}"; Parameters: "--autostart off"; WorkingDir: "{app}"; Flags: runhidden waituntilterminated; Tasks: not autostart; Check: ShouldApplyAutostartChoice
; Interactive install: let user launch Livepaper immediately (opens Manager Window).
Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent
; Silent auto-update from background startup: relaunch quietly in the tray.
Filename: "{app}\{#MyAppExeName}"; Parameters: "--background"; WorkingDir: "{app}"; Flags: nowait; Check: IsSilentBackgroundUpdate
; Silent auto-update triggered by user "Restart to update": relaunch into Manager Window.
Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; Flags: nowait; Check: IsSilentForegroundUpdate

[Code]
const
  WM_QUERYENDSESSION = $0011;
  WM_ENDSESSION      = $0016;
  SMTO_ABORTIFHUNG   = $0002;
  LIVEPAPER_CLASS    = 'Livepaper.Hidden';
  LIVEPAPER_MUTEX    = 'Local\Livepaper.SingleInstance';
  RUN_SUBKEY         = 'Software\Microsoft\Windows\CurrentVersion\Run';

var
  WasAlreadyInstalled: Boolean;

function SendMessageTimeoutW(
  hWnd: HWND;
  Msg: Cardinal;
  wParam: LongInt;
  lParam: LongInt;
  fuFlags: Cardinal;
  uTimeout: Cardinal;
  var lpdwResult: Cardinal): Cardinal;
  external 'SendMessageTimeoutW@user32.dll stdcall';

procedure SHChangeNotifyPath(
  wEventId: LongInt;
  uFlags: Cardinal;
  dwItem1: string;
  dwItem2: Cardinal);
  external 'SHChangeNotify@shell32.dll stdcall';

procedure SHChangeNotifyNull(
  wEventId: LongInt;
  uFlags: Cardinal;
  dwItem1: Cardinal;
  dwItem2: Cardinal);
  external 'SHChangeNotify@shell32.dll stdcall';

procedure RefreshShellIcons();
var
  ExePath: string;
  StartLink: string;
  DesktopLink: string;
begin
  { Explorer caches icons by file path; notify it that the exe and shortcuts changed
    so upgrades immediately display the new icon instead of a cached older logo. }
  ExePath := ExpandConstant('{app}\{#MyAppExeName}');
  StartLink := ExpandConstant('{userprograms}\{#MyAppName}.lnk');
  DesktopLink := ExpandConstant('{userdesktop}\{#MyAppName}.lnk');
  if FileExists(ExePath) then
    SHChangeNotifyPath($00002000, $0005, ExePath, 0);
  if FileExists(StartLink) then
    SHChangeNotifyPath($00002000, $0005, StartLink, 0);
  if FileExists(DesktopLink) then
    SHChangeNotifyPath($00002000, $0005, DesktopLink, 0);
  SHChangeNotifyNull($08000000, $1000, 0, 0);
end;

function HasCmdLineSwitch(const SwitchName: string): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
  begin
    if CompareText(ParamStr(I), SwitchName) = 0 then
    begin
      Result := True;
      Exit;
    end;
  end;
end;

function IsSilentBackgroundUpdate(): Boolean;
begin
  Result := WizardSilent and HasCmdLineSwitch('/BACKGROUND');
end;

function IsSilentForegroundUpdate(): Boolean;
begin
  Result := WizardSilent and HasCmdLineSwitch('/LAUNCH') and (not HasCmdLineSwitch('/BACKGROUND'));
end;

function ShouldApplyAutostartChoice(): Boolean;
begin
  { Apply the installer's autostart task choice on fresh installs (interactive
    or silent) and interactive reinstalls. Skip during silent auto-updates over
    an existing install so the user's live in-app preference in config.toml is
    preserved untouched. }
  Result := not (WizardSilent and WasAlreadyInstalled);
end;

function IsLivepaperRunning(): Boolean;
begin
  Result := (FindWindowByClassName(LIVEPAPER_CLASS) <> 0) or CheckForMutexes(LIVEPAPER_MUTEX);
end;

procedure StopRunningLivepaper();
var
  Hwnd: HWND;
  MsgResult: Cardinal;
  ElapsedMs: Integer;
  ResultCode: Integer;
begin
  { Ask any running Livepaper instance to exit cleanly the same way Windows does
    at sign-out so it restores Explorer's normal wallpaper and removes its tray icon. }
  Hwnd := FindWindowByClassName(LIVEPAPER_CLASS);
  if Hwnd <> 0 then
  begin
    MsgResult := 0;
    SendMessageTimeoutW(Hwnd, WM_QUERYENDSESSION, 0, 0, SMTO_ABORTIFHUNG, 3000, MsgResult);
    SendMessageTimeoutW(Hwnd, WM_ENDSESSION, 1, 0, SMTO_ABORTIFHUNG, 3000, MsgResult);
  end;

  ElapsedMs := 0;
  while IsLivepaperRunning() and (ElapsedMs < 4000) do
  begin
    Sleep(100);
    ElapsedMs := ElapsedMs + 100;
  end;

  { Last-resort termination only if Livepaper failed to exit cleanly within 4 s. }
  if IsLivepaperRunning() then
  begin
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM {#MyAppExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Sleep(500);
  end
  else if (Hwnd <> 0) or (ElapsedMs > 0) then
  begin
    { Brief settle delay so Windows releases the executable image lock cleanly. }
    Sleep(200);
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  WasAlreadyInstalled := FileExists(ExpandConstant('{app}\{#MyAppExeName}'));
  StopRunningLivepaper();
  Result := '';
end;

function InitializeUninstall(): Boolean;
begin
  StopRunningLivepaper();
  Result := True;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    RefreshShellIcons();
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
  begin
    { Always remove the per-user startup entry even if it was toggled on later
      from inside Livepaper rather than during initial setup. }
    RegDeleteValue(HKCU, RUN_SUBKEY, 'Livepaper');

    { Clean up staged updates and cached preview/GIF files, while preserving
      %APPDATA%\Livepaper\config.toml so a reinstall keeps wallpaper history. }
    DelTree(ExpandConstant('{localappdata}\Livepaper\updates'), True, True, True);
    DelTree(ExpandConstant('{localappdata}\Livepaper\cache'), True, True, True);
    RemoveDir(ExpandConstant('{localappdata}\Livepaper'));
  end;
end;

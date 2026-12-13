; Inno Setup script for the Windows installer. Built in CI:
;   iscc /DVersion=<version> /DSource=<dir with codey.exe> packaging\windows\codey.iss
#ifndef Version
  #define Version "0.0.0"
#endif
#ifndef Source
  #define Source "..\..\target\release"
#endif

[Setup]
AppId={{6F4C2E8B-4D1A-4E8B-9C55-2B7A1D0C0DE1}
AppName=Codey
AppVersion={#Version}
AppPublisher=Codey
DefaultDirName={autopf}\Codey
DefaultGroupName=Codey
DisableProgramGroupPage=yes
; Per-user by default, so installing needs no administrator.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
OutputDir=..\..\target\packages
OutputBaseFilename=Codey_{#Version}_x64_setup
SetupIconFile=..\..\target\packages\codey.ico
UninstallDisplayIcon={app}\codey.ico
Compression=lzma2
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
WizardStyle=modern

[Files]
Source: "{#Source}\codey.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Source}\imc.exe"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "..\..\target\packages\codey.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Codey"; Filename: "{app}\codey.exe"; IconFilename: "{app}\codey.ico"
Name: "{autodesktop}\Codey"; Filename: "{app}\codey.exe"; IconFilename: "{app}\codey.ico"; Tasks: desktopicon

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Run]
Filename: "{app}\codey.exe"; Description: "{cm:LaunchProgram,Codey}"; Flags: nowait postinstall skipifsilent
; The in-app updater runs Setup silently with /RELAUNCH=1: start the new version.
Filename: "{app}\codey.exe"; Flags: nowait runasoriginaluser; Check: Relaunch

[UninstallRun]
; Only remove the logon task if it points at this installation.
Filename: "{app}\codey.exe"; Parameters: "service prepare-update"; Flags: runhidden waituntilterminated
Filename: "{app}\codey.exe"; Parameters: "service remove-owned"; Flags: runhidden waituntilterminated

[Code]
var
  RestartService: Boolean;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ProgramPath: String;
  Code: Integer;
begin
  Result := '';
  ProgramPath := ExpandConstant('{app}\codey.exe');
  if FileExists(ProgramPath) then begin
    { Old releases interpret unknown CLI arguments as a request to show a window.
      Always use this installer's CLI to prepare the old installation. }
    ExtractTemporaryFile('codey.exe');
    if ExecAsOriginalUser(ExpandConstant('{tmp}\codey.exe'), 'service prepare-update "' + ProgramPath + '"', '', SW_HIDE, ewWaitUntilTerminated, Code) then begin
      if Code = 10 then RestartService := True;
      if Code = 1 then Result := 'Codey could not finish shutting down its background service.';
    end;
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Code: Integer;
begin
  if (CurStep = ssPostInstall) and RestartService then
    ExecAsOriginalUser(ExpandConstant('{app}\codey.exe'), 'serve', '', SW_HIDE, ewNoWait, Code);
end;

function Relaunch: Boolean;
begin
  Result := ExpandConstant('{param:relaunch|0}') = '1';
end;

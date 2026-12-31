; DiskWise per-user installer. Compile with Inno Setup 6.

#ifndef MyAppVersion
  #define MyAppVersion "0.6.0"
#endif

#define MyAppName "DiskWise"
#define MyAppExeName "diskwise.exe"
#define MyAppTask "DiskWiseClean"

[Setup]
AppId={{7332E677-9A35-405D-A160-17A9B3DE9D6C}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppName}
DefaultDirName={localappdata}\Programs\DiskWise
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputDir=..\dist
OutputBaseFilename=DiskWise-Setup-{#MyAppVersion}
SetupIconFile=..\assets\diskwise.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
Compression=lzma
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=yes
RestartApplications=no
UsePreviousAppDir=yes
DirExistsWarning=no
AllowNoIcons=yes
MinVersion=10.0

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: checkedonce

[Files]
Source: "..\target\release\diskwise.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\diskwise.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\diskwise.ico"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\diskwise.ico"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[Code]
function ScheduledTaskExists: Boolean;
var
  ResultCode: Integer;
begin
  Result := Exec('schtasks.exe', '/Query /TN {#MyAppTask}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) and (ResultCode = 0);
end;

procedure UpdateScheduledTask;
var
  ResultCode: Integer;
  Params: String;
begin
  if not ScheduledTaskExists then
    Exit;
  Params := '/Change /TN {#MyAppTask} /TR "\"' + ExpandConstant('{app}\{#MyAppExeName}') + '\" --scheduled-clean"';
  Exec('schtasks.exe', Params, '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

procedure RemoveScheduledTask;
var
  ResultCode: Integer;
begin
  if ScheduledTaskExists then
    Exec('schtasks.exe', '/Delete /TN {#MyAppTask} /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    UpdateScheduledTask;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    RemoveScheduledTask;
end;

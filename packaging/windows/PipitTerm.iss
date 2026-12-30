#define AppName "PipitTerm"
#define AppExeName "PipitTerm.exe"
#define McpExeName "pipit-mcp.exe"
#define RepoRoot AddBackslash(SourcePath) + "..\..\"
#ifndef AppBinary
  #define AppBinary RepoRoot + "target\release\" + AppExeName
#endif
#ifndef AppVersion
  #define AppVersion GetVersionNumbersString(AppBinary)
#endif
#ifndef ChineseMessages
  #define ChineseMessages "compiler:Languages\ChineseSimplified.isl"
#endif

#ifndef McpBinary
  #define McpBinary RepoRoot + "target\release\" + McpExeName
#endif

[Setup]
AppId={{B8F7C2A1-4D9E-4B18-9F3C-7A6E2C1D8E50}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher=Pipit
VersionInfoVersion={#GetVersionNumbersString(AppBinary)}
VersionInfoTextVersion={#AppVersion}
VersionInfoProductName={#AppName}
VersionInfoDescription={#AppName} Setup
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
UninstallDisplayIcon={app}\{#AppExeName}
UninstallDisplayName={#AppName}
WizardStyle=modern
WizardSmallImageFile=wizard-small.bmp
CloseApplications=yes
CloseApplicationsFilter={#AppExeName},{#McpExeName}
OutputDir={#RepoRoot}dist
OutputBaseFilename=PipitTerm-{#AppVersion}-windows-x86_64-setup
Compression=lzma2
SetupIconFile={#RepoRoot}assets\icons\pipit-term.ico

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "zh_CN"; MessagesFile: "{#ChineseMessages}"

[CustomMessages]
en.ClosePipit=Close PipitTerm before uninstalling, then click Retry.
zh_CN.ClosePipit=请关闭 PipitTerm，然后点击“重试”继续卸载。
en.DeletePipitData=Permanently delete the local Vault and settings in these folders?%n%n%1%n%2
zh_CN.DeletePipitData=是否永久删除以下目录中的本地保险库与设置？%n%n%1%n%2
en.DeletePipitDataFailed=Some PipitTerm data could not be deleted. Close any programs using these files and remove them manually.
zh_CN.DeletePipitDataFailed=部分 PipitTerm 数据无法删除。请关闭正在使用这些文件的程序，然后手动删除。

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#AppBinary}"; DestDir: "{app}"; DestName: "{#AppExeName}"; Flags: ignoreversion
Source: "{#McpBinary}"; DestDir: "{app}"; DestName: "{#McpExeName}"; Flags: ignoreversion
Source: "README.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoRoot}README.md"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#RepoRoot}LICENSE"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#RepoRoot}LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist

[Registry]
Root: HKCU; Subkey: "Software\Classes\pipit"; ValueType: string; ValueName: ""; ValueData: "URL:PipitTerm"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\pipit"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\pipit\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExeName}"" --open-url ""%1"""
Root: HKCU; Subkey: "Software\Classes\PipitTerm.ssh"; ValueType: string; ValueName: ""; ValueData: "URL:SSH"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\PipitTerm.ssh"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\PipitTerm.ssh\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExeName}"" --open-url ""%1"""
Root: HKCU; Subkey: "Software\Classes\PipitTerm.telnet"; ValueType: string; ValueName: ""; ValueData: "URL:Telnet"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\PipitTerm.telnet"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\PipitTerm.telnet\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExeName}"" --open-url ""%1"""
Root: HKCU; Subkey: "Software\PipitTerm\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "{#AppName}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\PipitTerm\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "PipitTerm SSH and Telnet client"
Root: HKCU; Subkey: "Software\PipitTerm\Capabilities\URLAssociations"; ValueType: string; ValueName: "ssh"; ValueData: "PipitTerm.ssh"
Root: HKCU; Subkey: "Software\PipitTerm\Capabilities\URLAssociations"; ValueType: string; ValueName: "telnet"; ValueData: "PipitTerm.telnet"
Root: HKCU; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "{#AppName}"; ValueData: "Software\PipitTerm\Capabilities"; Flags: uninsdeletevalue

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

[Code]
procedure CurStepChanged(CurStep: TSetupStep);
var
  Scope: String;
begin
  if CurStep = ssPostInstall then
  begin
    if IsAdminInstallMode then Scope := 'machine' else Scope := 'user';
    SaveStringToFile(ExpandConstant('{app}\.pipit-install-scope'), Scope, False);
  end;
end;

function PipitIsRunning: Boolean;
var
  Locator, Services, Processes: Variant;
begin
  try
    Locator := CreateOleObject('WbemScripting.SWbemLocator');
    Services := Locator.ConnectServer('.', 'root\CIMV2');
    Processes := Services.ExecQuery('SELECT ProcessId FROM Win32_Process WHERE Name = ''{#AppExeName}''');
    Result := Processes.Count > 0;
  except
    Log(GetExceptionMessage);
    Result := FindWindowByWindowName('{#AppName}') <> 0;
  end;
end;

function InitializeUninstall: Boolean;
begin
  Result := False;
  while PipitIsRunning do
  begin
    Log('PipitTerm is running.');
    if UninstallSilent then
      Exit;
    if SuppressibleMsgBox(CustomMessage('ClosePipit'), mbInformation, MB_RETRYCANCEL, IDCANCEL) <> IDRETRY then
      Exit;
  end;
  Result := True;
end;

procedure DeleteDataFile(const Path: String; var Failed: Boolean);
begin
  if FileExists(Path) then
    if not DeleteFile(Path) then
    begin
      Log('Could not delete ' + Path);
      Failed := True;
    end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  VaultDir, SettingsDir, PluginsDir: String;
  Failed: Boolean;
begin
  if (CurUninstallStep <> usPostUninstall) or UninstallSilent then
    Exit;

  { Automatic uninstall during an upgrade is silent, so this only clears
    application-managed plugins on an interactive full uninstall. }
  PluginsDir := ExpandConstant('{app}\plugins');
  if DirExists(PluginsDir) then
  begin
    if not DelTree(PluginsDir, True, True, True) then
      Log('Could not delete ' + PluginsDir);
  end;

  VaultDir := ExpandConstant('{localappdata}\PipitTerm');
  SettingsDir := ExpandConstant('{userappdata}\PipitTerm');
  if not (DirExists(VaultDir) or FileExists(SettingsDir + '\settings.json') or
    FileExists(SettingsDir + '\settings.json.bak') or FileExists(SettingsDir + '\settings.json.tmp')) then
    Exit;
  if SuppressibleMsgBox(FmtMessage(CustomMessage('DeletePipitData'), [VaultDir, SettingsDir]),
    mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) <> IDYES then
    Exit;

  Failed := False;
  DeleteDataFile(VaultDir + '\vault.db', Failed);
  DeleteDataFile(VaultDir + '\vault.db-wal', Failed);
  DeleteDataFile(VaultDir + '\vault.db-shm', Failed);
  DeleteDataFile(VaultDir + '\vault.db-journal', Failed);
  DeleteDataFile(VaultDir + '\settings.json', Failed);
  DeleteDataFile(SettingsDir + '\settings.json', Failed);
  DeleteDataFile(SettingsDir + '\settings.json.bak', Failed);
  DeleteDataFile(SettingsDir + '\settings.json.tmp', Failed);
  RemoveDir(VaultDir);
  RemoveDir(SettingsDir);
  if Failed then
    SuppressibleMsgBox(CustomMessage('DeletePipitDataFailed'), mbError, MB_OK, IDOK);
end;

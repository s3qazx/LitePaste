; LitePaste Windows Installer (Inno Setup 6)
; 默认单用户静默路径（%LOCALAPPDATA%\Programs\LitePaste），无需管理员提权，覆盖升级自动优雅退出旧实例并保留用户历史数据。

#ifndef MyAppVersion
  #define MyAppVersion "0.7.0"
#endif
#ifndef MyAppReleaseTag
  #define MyAppReleaseTag "v" + MyAppVersion
#endif
#ifndef SourceDir
  #define SourceDir "..\..\target\package\LitePaste-dev-windows-x64"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\target\dist"
#endif
#ifndef OutputBaseFilename
  #define OutputBaseFilename "LitePaste-" + MyAppReleaseTag + "-windows-x64-setup"
#endif

[Setup]
AppId={{8F5E3A91-2B74-4E6D-9C12-7A4D5E2F1088}
AppName=LitePaste
AppVersion={#MyAppVersion}
AppVerName=LitePaste {#MyAppReleaseTag}
AppPublisher=LitePaste
AppPublisherURL=https://github.com/s3qazx/LitePaste
AppSupportURL=https://github.com/s3qazx/LitePaste/issues
AppUpdatesURL=https://github.com/s3qazx/LitePaste/releases
VersionInfoVersion={#MyAppVersion}.0
VersionInfoProductName=LitePaste
VersionInfoDescription=LitePaste Windows Clipboard Manager Setup
DefaultDirName={autopf}\LitePaste
DefaultGroupName=LitePaste
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
UninstallDisplayIcon={app}\litepaste.exe
UninstallDisplayName=LitePaste
UsePreviousAppDir=yes
UsePreviousTasks=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Additional shortcuts:"; Flags: unchecked
Name: "autostart"; Description: "Launch LitePaste silently on Windows startup (--hidden)"; GroupDescription: "Startup:"

[Files]
Source: "{#SourceDir}\litepaste.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\CHANGELOG.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\BUILD-INFO.json"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\docs\*"; DestDir: "{app}\docs"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#SourceDir}\ocr\*"; DestDir: "{app}\ocr"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\LitePaste"; Filename: "{app}\litepaste.exe"
Name: "{autodesktop}\LitePaste"; Filename: "{app}\litepaste.exe"; Tasks: desktopicon

[Registry]
; 与应用内设置开关共用 HKCU\Software\Microsoft\Windows\CurrentVersion\Run\LitePaste
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "LitePaste"; ValueData: """{app}\litepaste.exe"" --hidden"; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\litepaste.exe"; Parameters: "--wait-prev"; Description: "Launch LitePaste"; Flags: nowait postinstall skipifsilent
Filename: "{app}\litepaste.exe"; Parameters: "--wait-prev --updated {#MyAppReleaseTag}"; Flags: nowait skipifnotsilent

[Code]
const
  WM_COMMAND = $0111;
  LITEPASTE_MENU_EXIT = 2006;
  LITEPASTE_HOST_CLASS = 'LitePasteHiddenHostClass';

procedure CloseRunningLitePaste;
var
  HostWnd: HWND;
  Attempts: Integer;
begin
  HostWnd := FindWindowByClassName(LITEPASTE_HOST_CLASS);
  if HostWnd <> 0 then
  begin
    PostMessage(HostWnd, WM_COMMAND, LITEPASTE_MENU_EXIT, 0);
    Attempts := 0;
    while (FindWindowByClassName(LITEPASTE_HOST_CLASS) <> 0) and (Attempts < 25) do
    begin
      Sleep(200);
      Attempts := Attempts + 1;
    end;
    // 留出极短缓冲以便操作系统释放 litepaste.exe 与 ocr\onnxruntime.dll 句柄
    Sleep(250);
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  CloseRunningLitePaste;
end;

function InitializeUninstall(): Boolean;
begin
  CloseRunningLitePaste;
  Result := True;
end;

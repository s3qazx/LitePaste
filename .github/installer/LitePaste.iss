; LitePaste Windows Commercial Installer (Inno Setup 6)
; 默认单用户路径（%LOCALAPPDATA%\Programs\LitePaste），无需管理员提权；
; 支持简体中文/英文双语向导、可选代码签名钩子、旧实例退出强确认、覆盖升级保留数据，以及手动卸载时可选清理个人剪贴板历史与加密密钥。

#ifndef MyAppVersion
  #define MyAppVersion "1.1.0"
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
AppCopyright=Copyright (c) 2026 LitePaste Contributors (s3qazx)
AppPublisherURL=https://github.com/s3qazx/LitePaste
AppSupportURL=https://github.com/s3qazx/LitePaste/issues
AppUpdatesURL=https://github.com/s3qazx/LitePaste/releases
VersionInfoVersion={#MyAppVersion}.0
VersionInfoCompany=LitePaste
VersionInfoCopyright=Copyright (c) 2026 LitePaste Contributors (s3qazx)
VersionInfoProductName=LitePaste
VersionInfoDescription=LitePaste Windows Clipboard Workbench Setup
DefaultDirName={autopf}\LitePaste
DefaultGroupName=LitePaste
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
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
ShowLanguageDialog=auto
#if FileExists(SourceDir + "\LICENSE.txt")
LicenseFile={#SourceDir}\LICENSE.txt
#elif FileExists(SourceDir + "\docs\LICENSE.txt")
LicenseFile={#SourceDir}\docs\LICENSE.txt
#endif
#ifdef SignToolCmd
SignTool={#SignToolCmd}
SignedUninstaller=yes
#endif

[Languages]
#if FileExists(AddBackslash(CompilerPath) + "Languages\ChineseSimplified.isl")
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
#else
Name: "chinesesimplified"; MessagesFile: "compiler:Default.isl"
#endif
Name: "english"; MessagesFile: "compiler:Default.isl"

[Messages]
chinesesimplified.SetupAppTitle=安装 LitePaste
chinesesimplified.SetupWindowTitle=安装 - %1
chinesesimplified.UninstallAppTitle=卸载 LitePaste
chinesesimplified.UninstallAppFullTitle=%1 卸载程序
chinesesimplified.WelcomeLabel1=欢迎使用 [name] 安装向导
chinesesimplified.WelcomeLabel2=本向导将在你的电脑上安装 [name/ver]（极简轻量、本地优先的 Windows 剪贴板工作台）。%n%n覆盖升级会自动保留你的现有剪贴板历史、收藏与自定义 OCR 模型。
chinesesimplified.ClickNext=点击“下一步”继续，或点击“取消”退出安装。
chinesesimplified.ButtonNext=下一步(&N) >
chinesesimplified.ButtonBack=< 上一步(&B)
chinesesimplified.ButtonInstall=安装(&I)
chinesesimplified.ButtonCancel=取消
chinesesimplified.ButtonFinish=完成(&F)
chinesesimplified.ButtonYes=是(&Y)
chinesesimplified.ButtonNo=否(&N)
chinesesimplified.SelectDirDesc=你要将 [name] 安装在何处？
chinesesimplified.SelectTasksDesc=请选择需要执行的附加任务：
chinesesimplified.ReadyLabel1=已准备好在你的电脑上安装 [name]。
chinesesimplified.FinishedHeadingLabel=[name] 安装完成
chinesesimplified.FinishedLabel=已在你的电脑上完成安装 [name]。安装完成后按 Win+V 即可呼出剪贴板面板。

[CustomMessages]
chinesesimplified.CreateDesktopIcon=创建桌面快捷方式(&D)
english.CreateDesktopIcon=Create a &desktop shortcut
chinesesimplified.AdditionalShortcuts=快捷方式：
english.AdditionalShortcuts=Additional shortcuts:
chinesesimplified.AutostartTask=随 Windows 登录静默启动 LitePaste（后台驻留系统托盘，默认不勾选）
english.AutostartTask=Launch LitePaste silently on Windows startup (--hidden)
chinesesimplified.StartupGroup=启动项：
english.StartupGroup=Startup:
chinesesimplified.LaunchApp=立即启动 LitePaste
english.LaunchApp=Launch LitePaste
chinesesimplified.CloseAppFailed=无法自动关闭正在运行的 LitePaste 实例，请先从右下角系统托盘退出 LitePaste 后重试。
english.CloseAppFailed=Could not close the running LitePaste instance automatically. Please exit LitePaste from the system tray and retry.
chinesesimplified.AskPurgeData=是否同时删除保存在本机的个人剪贴板历史数据、图片缓存及已保存的 OCR API 密钥？%n%n选择“否”（推荐）将保留历史数据以便日后重装恢复；选择“是”将永久清除 LitePaste 本地数据（不会删除外部目录中的非 LitePaste 文件）。
english.AskPurgeData=Do you also want to delete your local clipboard history database, cached images, and saved OCR API keys?%n%nChoose "No" (recommended) to keep your history for future reinstalls, or "Yes" to permanently remove LitePaste user data.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalShortcuts}"; Flags: unchecked
Name: "autostart"; Description: "{cm:AutostartTask}"; GroupDescription: "{cm:StartupGroup}"; Flags: unchecked

[Files]
Source: "{#SourceDir}\litepaste.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\CHANGELOG.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\BUILD-INFO.json"; DestDir: "{app}"; Flags: ignoreversion
#if FileExists(SourceDir + "\LICENSE")
Source: "{#SourceDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
#elif FileExists(SourceDir + "\docs\LICENSE.txt")
Source: "{#SourceDir}\docs\LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion
#endif
Source: "{#SourceDir}\docs\*"; DestDir: "{app}\docs"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#SourceDir}\ocr\*"; DestDir: "{app}\ocr"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\LitePaste"; Filename: "{app}\litepaste.exe"
Name: "{autodesktop}\LitePaste"; Filename: "{app}\litepaste.exe"; Tasks: desktopicon

[Registry]
; 与应用内设置开关共用 HKCU\Software\Microsoft\Windows\CurrentVersion\Run\LitePaste
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "LitePaste"; ValueData: """{app}\litepaste.exe"" --hidden"; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\litepaste.exe"; Parameters: "--wait-prev"; Description: "{cm:LaunchApp}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\litepaste.exe"; Parameters: "--wait-prev --updated {#MyAppReleaseTag}"; Flags: nowait skipifnotsilent

[Code]
const
  WM_COMMAND = $0111;
  LITEPASTE_MENU_EXIT = 2006;
  LITEPASTE_HOST_CLASS = 'LitePasteHiddenHostClass';

function TryCloseRunningLitePaste(): Boolean;
var
  HostWnd: HWND;
  Attempts: Integer;
begin
  HostWnd := FindWindowByClassName(LITEPASTE_HOST_CLASS);
  if HostWnd <> 0 then
  begin
    PostMessage(HostWnd, WM_COMMAND, LITEPASTE_MENU_EXIT, 0);
    Attempts := 0;
    while (FindWindowByClassName(LITEPASTE_HOST_CLASS) <> 0) and (Attempts < 30) do
    begin
      Sleep(200);
      Attempts := Attempts + 1;
    end;
    // 留出缓冲以便操作系统释放 litepaste.exe 与 ocr\onnxruntime.dll 句柄
    Sleep(300);
  end;
  Result := (FindWindowByClassName(LITEPASTE_HOST_CLASS) = 0);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  if not TryCloseRunningLitePaste() then
    Result := CustomMessage('CloseAppFailed')
  else
    Result := '';
end;

function InitializeUninstall(): Boolean;
begin
  if not TryCloseRunningLitePaste() then
  begin
    if not UninstallSilent then
      MsgBox(CustomMessage('CloseAppFailed'), mbError, MB_OK);
    Result := False;
    Exit;
  end;
  Result := True;
end;

function NormalizeCheckDir(const RawDir: String): String;
begin
  Result := RemoveBackslashUnlessRoot(Trim(RawDir));
  if Copy(Result, 1, 4) = '\\?\' then
    Delete(Result, 1, 4);
end;

function IsUnsafeRootDir(const CleanDir: String): Boolean;
begin
  Result := (CleanDir = '') or
            (Copy(CleanDir, 1, 2) = '\\') or
            (Uppercase(Copy(CleanDir, 1, 4)) = 'UNC\') or
            ((Length(CleanDir) <= 3) and (Pos(':', CleanDir) > 0));
end;

function IsHexLen(const S: String; const ExpectedLen: Integer): Boolean;
var
  I: Integer;
  Ch: Char;
begin
  if (ExpectedLen <= 0) or (Length(S) <> ExpectedLen) then
  begin
    Result := False;
    Exit;
  end;
  for I := 1 to ExpectedLen do
  begin
    Ch := S[I];
    if not (((Ch >= '0') and (Ch <= '9')) or ((Ch >= 'a') and (Ch <= 'f')) or ((Ch >= 'A') and (Ch <= 'F'))) then
    begin
      Result := False;
      Exit;
    end;
  end;
  Result := True;
end;

function IsManagedImageExt(const Ext: String): Boolean;
begin
  Result := (Ext = 'png') or (Ext = 'jpg') or (Ext = 'jpeg') or (Ext = 'bmp') or
            (Ext = 'webp') or (Ext = 'gif') or (Ext = 'apng') or (Ext = 'bin');
end;

function IsManagedImageFileName(const FileName: String): Boolean;
var
  LowerName, Stem, Ext, LegacyCore: String;
  DotPos: Integer;
begin
  LowerName := Lowercase(FileName);
  if (Copy(LowerName, 1, 3) = 'th_') and (Length(LowerName) = 77) and
     (Copy(LowerName, 68, 10) = '_thumb.png') and IsHexLen(Copy(LowerName, 4, 64), 64) then
  begin
    Result := True;
    Exit;
  end;
  if (Length(LowerName) = 74) and (Copy(LowerName, 65, 10) = '_thumb.png') and
     IsHexLen(Copy(LowerName, 1, 64), 64) then
  begin
    Result := True;
    Exit;
  end;
  // 历史旧版命名仅允许 clip_<12..64位十六进制>.png 或 clip_<12..64位十六进制>_thumb.png
  if (Copy(LowerName, 1, 5) = 'clip_') and (Copy(LowerName, Length(LowerName) - 3, 4) = '.png') then
  begin
    if (Length(LowerName) > 15) and (Copy(LowerName, Length(LowerName) - 9, 10) = '_thumb.png') then
      LegacyCore := Copy(LowerName, 6, Length(LowerName) - 15)
    else
      LegacyCore := Copy(LowerName, 6, Length(LowerName) - 9);
    if (Length(LegacyCore) >= 12) and (Length(LegacyCore) <= 64) and IsHexLen(LegacyCore, Length(LegacyCore)) then
    begin
      Result := True;
      Exit;
    end;
  end;
  DotPos := Pos('.', LowerName);
  if (DotPos > 1) and (Pos('.', Copy(LowerName, DotPos + 1, Length(LowerName))) = 0) then
  begin
    Stem := Copy(LowerName, 1, DotPos - 1);
    Ext := Copy(LowerName, DotPos + 1, Length(LowerName) - DotPos);
    if IsHexLen(Stem, 64) and IsManagedImageExt(Ext) then
    begin
      Result := True;
      Exit;
    end;
  end;
  Result := False;
end;

function IsManagedAppIconFileName(const FileName: String): Boolean;
var
  LowerName, Stem, Ext: String;
  DotPos: Integer;
begin
  LowerName := Lowercase(FileName);
  if (Copy(LowerName, 1, 4) = 'app_') and (Length(LowerName) = 32) and
     (Copy(LowerName, 29, 4) = '.png') and IsHexLen(Copy(LowerName, 5, 24), 24) then
  begin
    Result := True;
    Exit;
  end;
  DotPos := Pos('.', LowerName);
  if (DotPos > 1) and (Pos('.', Copy(LowerName, DotPos + 1, Length(LowerName))) = 0) then
  begin
    Stem := Copy(LowerName, 1, DotPos - 1);
    Ext := Copy(LowerName, DotPos + 1, Length(LowerName) - DotPos);
    if IsHexLen(Stem, 64) and ((Ext = 'png') or (Ext = 'ico') or (Ext = 'bin')) then
    begin
      Result := True;
      Exit;
    end;
  end;
  Result := False;
end;

procedure PurgeManagedSubdirFiles(const SubDir: String; const Mode: Integer);
var
  FindRec: TFindRec;
  MatchOk: Boolean;
  LowerName: String;
begin
  if not DirExists(SubDir) then
    Exit;
  if FindFirst(AddBackslash(SubDir) + '*', FindRec) then
  begin
    try
      repeat
        if (FindRec.Attributes and FILE_ATTRIBUTE_DIRECTORY) = 0 then
        begin
          LowerName := Lowercase(FindRec.Name);
          if Mode = 1 then
            MatchOk := IsManagedImageFileName(FindRec.Name)
          else if Mode = 2 then
            MatchOk := IsManagedAppIconFileName(FindRec.Name)
          else
            MatchOk := (LowerName = 'events.jsonl') or (LowerName = 'events.1.jsonl') or (LowerName = 'crash-summary.json');
          if MatchOk then
            DeleteFile(AddBackslash(SubDir) + FindRec.Name);
        end;
      until not FindNext(FindRec);
    finally
      FindClose(FindRec);
    end;
  end;
  // 仅当子目录已无任何用户自有文件时才移除空目录
  RemoveDir(SubDir);
end;

function HasLitePasteDbMarker(const DataDir: String): Boolean;
var
  FindRec: TFindRec;
begin
  // 不以 litepaste.pre_v06.db.bak 作为归属证据（旧迁移快照可能写入父级目录）
  Result := FileExists(AddBackslash(DataDir) + '.litepaste-managed-root') or
            FileExists(AddBackslash(DataDir) + 'litepaste.db');
  if (not Result) and FindFirst(AddBackslash(DataDir) + 'litepaste.db.corrupt-*', FindRec) then
  begin
    Result := True;
    FindClose(FindRec);
  end;
end;

procedure DeleteMatchingFiles(const DirPath, Pattern: String);
var
  FindRec: TFindRec;
begin
  if FindFirst(AddBackslash(DirPath) + Pattern, FindRec) then
  begin
    try
      repeat
        if (FindRec.Attributes and FILE_ATTRIBUTE_DIRECTORY) = 0 then
          DeleteFile(AddBackslash(DirPath) + FindRec.Name);
      until not FindNext(FindRec);
    finally
      FindClose(FindRec);
    end;
  end;
end;

procedure SafeRemoveManagedDataDir(const DataDir: String; const RequireDbMarker: Boolean);
var
  CleanDir: String;
begin
  CleanDir := NormalizeCheckDir(DataDir);
  if IsUnsafeRootDir(CleanDir) or (not DirExists(CleanDir)) then
    Exit;
  // 对外部自定义数据目录强制校验归属标记，且仅按受管文件模式精确清理，绝不递归盲删子目录
  if RequireDbMarker and (not HasLitePasteDbMarker(CleanDir)) then
    Exit;
  DeleteFile(AddBackslash(CleanDir) + 'litepaste.db');
  DeleteFile(AddBackslash(CleanDir) + 'litepaste.db-wal');
  DeleteFile(AddBackslash(CleanDir) + 'litepaste.db-shm');
  DeleteFile(AddBackslash(CleanDir) + 'litepaste.db-journal');
  DeleteFile(AddBackslash(CleanDir) + 'litepaste.pre_v06.db.bak');
  DeleteFile(AddBackslash(CleanDir) + 'litepaste.pre_v06.db.bak.partial');
  DeleteFile(AddBackslash(CleanDir) + '.litepaste-cleanup-pending');
  DeleteFile(AddBackslash(CleanDir) + '.litepaste-managed-root');
  DeleteMatchingFiles(CleanDir, 'litepaste.db.corrupt-*');
  DeleteFile(AddBackslash(CleanDir) + 'data_root.txt');
  if RequireDbMarker then
  begin
    PurgeManagedSubdirFiles(AddBackslash(CleanDir) + 'images', 1);
    PurgeManagedSubdirFiles(AddBackslash(CleanDir) + 'app_icons', 2);
    PurgeManagedSubdirFiles(AddBackslash(CleanDir) + 'diagnostics', 3);
  end
  else
  begin
    DelTree(AddBackslash(CleanDir) + 'images', True, True, True);
    DelTree(AddBackslash(CleanDir) + 'app_icons', True, True, True);
    DelTree(AddBackslash(CleanDir) + 'diagnostics', True, True, True);
  end;
  RemoveDir(CleanDir);
end;

procedure PurgePersonalDataIfConfirmed();
var
  LocalAppData, BootstrapParent, DefaultDataDir, DefaultConfigDir, PointerPath, CustomDirAnsi: AnsiString;
  CustomDir: String;
begin
  // 静默卸载或覆盖安装绝不清理用户个人数据
  if UninstallSilent then
    Exit;

  if MsgBox(CustomMessage('AskPurgeData'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2) <> IDYES then
    Exit;

  LocalAppData := ExpandConstant('{localappdata}');
  BootstrapParent := AddBackslash(LocalAppData) + 'LitePaste\LitePaste';
  DefaultDataDir := AddBackslash(BootstrapParent) + 'data';
  DefaultConfigDir := AddBackslash(BootstrapParent) + 'config';

  // 检查是否配置了自定义数据目录（强制 RequireDbMarker=True 校验归属指纹）
  PointerPath := AddBackslash(DefaultDataDir) + 'data_root.txt';
  if FileExists(PointerPath) and LoadStringFromFile(PointerPath, CustomDirAnsi) then
  begin
    CustomDir := Trim(String(CustomDirAnsi));
    if (CustomDir <> '') and DirExists(CustomDir) then
      SafeRemoveManagedDataDir(CustomDir, True);
  end;
  PointerPath := AddBackslash(BootstrapParent) + 'data_root.txt';
  if FileExists(PointerPath) and LoadStringFromFile(PointerPath, CustomDirAnsi) then
  begin
    CustomDir := Trim(String(CustomDirAnsi));
    if (CustomDir <> '') and DirExists(CustomDir) then
      SafeRemoveManagedDataDir(CustomDir, True);
  end;

  SafeRemoveManagedDataDir(DefaultDataDir, False);
  SafeRemoveManagedDataDir(BootstrapParent, False);

  if DirExists(DefaultConfigDir) then
  begin
    DeleteFile(AddBackslash(DefaultConfigDir) + 'ocr_api_key.dpapi');
    DelTree(AddBackslash(DefaultConfigDir) + 'diagnostics', True, True, True);
    RemoveDir(DefaultConfigDir);
  end;

  RemoveDir(BootstrapParent);
  RemoveDir(AddBackslash(LocalAppData) + 'LitePaste');
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    PurgePersonalDataIfConfirmed();
end;

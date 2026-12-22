; LitePaste Windows Commercial Installer (Inno Setup 6)
; 默认单用户路径（%LOCALAPPDATA%\Programs\LitePaste），无需管理员提权；
; 支持简体中文/英文双语向导、可选代码签名钩子、旧实例退出强确认、覆盖升级保留数据，以及手动卸载时可选清理个人剪贴板历史与加密密钥。

#ifndef MyAppVersion
  #define MyAppVersion "1.2.0"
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
#define _VerClean Copy(MyAppVersion, 1, Pos("-", MyAppVersion + "-") - 1)
#define _VerClean Copy(_VerClean, 1, Pos("+", _VerClean + "+") - 1)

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
VersionInfoVersion={#_VerClean}.0
VersionInfoCompany=LitePaste
VersionInfoCopyright=Copyright (c) 2026 LitePaste Contributors (s3qazx)
VersionInfoProductName=LitePaste
VersionInfoDescription=LitePaste Clipboard Workbench for Windows (Iced)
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
#ifdef SignToolName
SignTool={#SignToolName}
SignedUninstaller=yes
#endif

[Languages]
#if FileExists(AddBackslash(CompilerPath) + "Languages\ChineseSimplified.isl")
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
#else
Name: "chinesesimplified"; MessagesFile: "compiler:Default.isl"
#endif
Name: "english"; MessagesFile: "compiler:Default.isl"

[LangOptions]
chinesesimplified.LanguageName=简体中文
chinesesimplified.LanguageID=$0804
chinesesimplified.LanguageCodePage=936

[Messages]
#if !FileExists(AddBackslash(CompilerPath) + "Languages\ChineseSimplified.isl")
chinesesimplified.SelectLanguageTitle=选择安装语言
chinesesimplified.SelectLanguageLabel=请选择安装向导使用的语言。
chinesesimplified.WizardLicense=许可协议
chinesesimplified.LicenseLabel=请先阅读软件许可协议。
chinesesimplified.LicenseLabel3=阅读下方的 MIT 许可协议。接受协议后，点击“下一步”继续安装。
chinesesimplified.LicenseAccepted=我接受协议(&A)
chinesesimplified.LicenseNotAccepted=我不接受协议(&D)
chinesesimplified.WizardSelectDir=选择安装位置
chinesesimplified.SelectDirLabel3=安装程序将把 [name] 安装到以下文件夹。
chinesesimplified.SelectDirBrowseLabel=点击“浏览”更换位置，或点击“下一步”继续。
chinesesimplified.DiskSpaceGBLabel=至少需要 [gb] GB 的可用磁盘空间。
chinesesimplified.DiskSpaceMBLabel=至少需要 [mb] MB 的可用磁盘空间。
chinesesimplified.ButtonBrowse=浏览(&B)…
chinesesimplified.ButtonWizardBrowse=浏览(&R)…
chinesesimplified.ButtonNewFolder=新建文件夹(&M)
chinesesimplified.ButtonOK=确定
chinesesimplified.BrowseDialogTitle=选择文件夹
chinesesimplified.BrowseDialogLabel=选择要使用的文件夹，然后点击“确定”。
chinesesimplified.DirExistsTitle=文件夹已存在
chinesesimplified.DirExists=文件夹 %1 已存在，是否继续安装到此处？
chinesesimplified.WizardSelectTasks=选择附加任务
chinesesimplified.SelectTasksLabel2=选择安装 [name] 时需要执行的附加任务，然后点击“下一步”。
chinesesimplified.WizardReady=准备安装
chinesesimplified.ReadyLabel2a=点击“安装”继续，或点击“上一步”检查和修改设置。
chinesesimplified.ReadyLabel2b=点击“安装”继续。
chinesesimplified.ReadyMemoDir=安装位置
chinesesimplified.ReadyMemoTasks=附加任务
chinesesimplified.WizardPreparing=正在准备安装
chinesesimplified.PreparingDesc=正在准备安装 [name]。
chinesesimplified.WizardInstalling=正在安装
chinesesimplified.InstallingLabel=正在安装 [name]，请稍候。
chinesesimplified.StatusCreateDirs=正在创建目录…
chinesesimplified.StatusExtractFiles=正在解压文件…
chinesesimplified.StatusCreateIcons=正在创建快捷方式…
chinesesimplified.StatusCreateRegistryEntries=正在写入注册表…
chinesesimplified.StatusSavingUninstall=正在保存卸载信息…
chinesesimplified.FinishedLabelNoIcons=[name] 已安装完成。
chinesesimplified.ClickFinish=点击“完成”退出安装向导。
chinesesimplified.ExitSetupTitle=退出安装
chinesesimplified.ExitSetupMessage=安装尚未完成，退出后不会安装 LitePaste。确定退出安装吗？
chinesesimplified.ConfirmUninstall=确定移除 %1 及其所有组件吗？
chinesesimplified.WizardUninstalling=正在卸载
chinesesimplified.UninstallStatusLabel=正在移除 %1，请稍候。
chinesesimplified.UninstalledAll=%1 已卸载。
chinesesimplified.UninstalledMost=%1 已卸载，部分文件需要手动移除。
#endif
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
chinesesimplified.FinishedLabel=已安装 [name]。默认按 Win+V 呼出面板，按空格键预览，按 Alt+X 打开偏好设置。
english.FinishedLabel=[name] has been installed. By default, Win+V opens the clipboard, Space previews a clip and Alt+X opens Preferences.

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
chinesesimplified.CloseAppElevatedFailed=检测到正在运行的 LitePaste 实例无法被当前权限关闭（可能以管理员身份运行）。请先从系统托盘退出 LitePaste，或以管理员身份重新运行安装/卸载程序。
english.CloseAppElevatedFailed=Could not send an exit signal to the running LitePaste instance (it may be running elevated). Please exit LitePaste from the system tray, or rerun setup/uninstaller as Administrator.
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
Filename: "{app}\litepaste.exe"; Parameters: "--wait-prev --updated ""{#MyAppReleaseTag}"""; Flags: nowait skipifnotsilent; Check: ShouldLaunch

[Code]
const
  LP_WM_COMMAND = $0111;
  LITEPASTE_MENU_EXIT = 2006;
  LITEPASTE_HOST_CLASS = 'LitePasteHiddenHostClass';
  LITEPASTE_INSTANCE_MUTEX = 'Local\LitePaste_SingleInstance_Mutex_v1';
  LP_INVALID_FILE_ATTRIBUTES = $FFFFFFFF;
  LP_FILE_ATTRIBUTE_REPARSE_POINT = $0400;
  LP_ERROR_FILE_NOT_FOUND = 2;
  LP_ERROR_ACCESS_DENIED = 5;
  LP_SYNCHRONIZE = $00100000;
  LP_CP_UTF8 = 65001;
  LP_MB_ERR_INVALID_CHARS = 8;

function OpenMutexW(dwDesiredAccess: LongWord; bInheritHandle: BOOL; lpName: String): THandle;
  external 'OpenMutexW@kernel32.dll stdcall';
function CloseHandle(hObject: THandle): BOOL;
  external 'CloseHandle@kernel32.dll stdcall';
function GetFileAttributesW(lpFileName: String): LongWord;
  external 'GetFileAttributesW@kernel32.dll stdcall';
function MultiByteToWideChar(CodePage: Cardinal; dwFlags: LongWord; const lpMultiByteStr: AnsiString; cbMultiByte: Integer; lpWideCharStr: String; cchWideChar: Integer): Integer;
  external 'MultiByteToWideChar@kernel32.dll stdcall';

function ShouldLaunch(): Boolean;
begin
  Result := ExpandConstant('{param:NOLAUNCH|0}') <> '1';
end;

function IsSingleInstanceMutexHeld(var AccessDenied: Boolean): Boolean;
var
  HMutex: THandle;
  Err: LongWord;
begin
  AccessDenied := False;
  HMutex := OpenMutexW(LP_SYNCHRONIZE, False, LITEPASTE_INSTANCE_MUTEX);
  if HMutex <> 0 then
  begin
    CloseHandle(HMutex);
    Result := True;
    Exit;
  end;
  Err := DLLGetLastError();
  if Err = LP_ERROR_ACCESS_DENIED then
  begin
    AccessDenied := True;
    Result := True;
    Exit;
  end;
  Result := (Err <> LP_ERROR_FILE_NOT_FOUND);
end;

function IsReparsePoint(const Path: String): Boolean;
var
  Attrs: LongWord;
begin
  Attrs := GetFileAttributesW(Path);
  Result := (Attrs <> LP_INVALID_FILE_ATTRIBUTES) and ((Attrs and LP_FILE_ATTRIBUTE_REPARSE_POINT) <> 0);
end;

function ReadUtf8TextFile(const Path: String; var Text: String): Boolean;
var
  RawAnsi: AnsiString;
  WideLen: Integer;
begin
  Text := '';
  if not LoadStringFromFile(Path, RawAnsi) then
  begin
    Result := False;
    Exit;
  end;
  // 剥离可选 UTF-8 BOM
  if (Length(RawAnsi) >= 3) and (RawAnsi[1] = #$EF) and (RawAnsi[2] = #$BB) and (RawAnsi[3] = #$BF) then
    Delete(RawAnsi, 1, 3);
  if Length(RawAnsi) = 0 then
  begin
    Result := True;
    Exit;
  end;
  // 按严格 UTF-8 解码，避免 Unicode 安装器用系统 ANSI 代码页把非 ASCII 自定义路径转为乱码
  WideLen := MultiByteToWideChar(LP_CP_UTF8, LP_MB_ERR_INVALID_CHARS, RawAnsi, Length(RawAnsi), '', 0);
  if WideLen <= 0 then
  begin
    Result := False;
    Exit;
  end;
  SetLength(Text, WideLen);
  if MultiByteToWideChar(LP_CP_UTF8, LP_MB_ERR_INVALID_CHARS, RawAnsi, Length(RawAnsi), Text, WideLen) <= 0 then
  begin
    Text := '';
    Result := False;
    Exit;
  end;
  Result := True;
end;

function TryCloseRunningLitePaste(var ErrorMsg: String): Boolean;
var
  HostWnd: HWND;
  Attempts: Integer;
  AccessDenied: Boolean;
begin
  ErrorMsg := '';
  HostWnd := FindWindowByClassName(LITEPASTE_HOST_CLASS);
  if HostWnd <> 0 then
  begin
    if not PostMessage(HostWnd, LP_WM_COMMAND, LITEPASTE_MENU_EXIT, 0) then
    begin
      // UIPI 阻断跨完整性级别消息时立即给出提权提示，避免无意义等待
      ErrorMsg := CustomMessage('CloseAppElevatedFailed');
      Result := False;
      Exit;
    end;
    Attempts := 0;
    while ((FindWindowByClassName(LITEPASTE_HOST_CLASS) <> 0) or IsSingleInstanceMutexHeld(AccessDenied)) and (Attempts < 50) do
    begin
      if AccessDenied then
      begin
        ErrorMsg := CustomMessage('CloseAppElevatedFailed');
        Result := False;
        Exit;
      end;
      Sleep(200);
      Attempts := Attempts + 1;
    end;
  end
  else
  begin
    Attempts := 0;
    while IsSingleInstanceMutexHeld(AccessDenied) and (Attempts < 30) do
    begin
      if AccessDenied then
      begin
        ErrorMsg := CustomMessage('CloseAppElevatedFailed');
        Result := False;
        Exit;
      end;
      Sleep(200);
      Attempts := Attempts + 1;
    end;
  end;
  if (FindWindowByClassName(LITEPASTE_HOST_CLASS) <> 0) or IsSingleInstanceMutexHeld(AccessDenied) then
  begin
    if AccessDenied then
      ErrorMsg := CustomMessage('CloseAppElevatedFailed')
    else
      ErrorMsg := CustomMessage('CloseAppFailed');
    Result := False;
    Exit;
  end;
  // 等待互斥量释放后留出短暂缓冲，便于操作系统完成文件句柄回收
  Sleep(150);
  Result := True;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  CloseErr: String;
begin
  if not TryCloseRunningLitePaste(CloseErr) then
    Result := CloseErr
  else
    Result := '';
end;

function InitializeUninstall(): Boolean;
var
  CloseErr: String;
begin
  if not TryCloseRunningLitePaste(CloseErr) then
  begin
    if not UninstallSilent then
      MsgBox(CloseErr, mbError, MB_OK);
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

function IsDigits(const S: String): Boolean;
var
  I: Integer;
begin
  Result := Length(S) > 0;
  for I := 1 to Length(S) do
    if (S[I] < '0') or (S[I] > '9') then
    begin
      Result := False;
      Exit;
    end;
end;

function IsManagedImageExt(const Ext: String): Boolean;
begin
  Result := (Ext = 'png') or (Ext = 'jpg') or (Ext = 'jpeg') or (Ext = 'bmp') or
            (Ext = 'webp') or (Ext = 'gif') or (Ext = 'apng') or (Ext = 'bin');
end;

function IsManagedImageFileName(const FileName: String): Boolean;
var
  LowerName, Rest, Part1, Stem, Ext, LegacyCore: String;
  DotPos, Sep1, Sep2: Integer;
begin
  LowerName := Lowercase(FileName);
  // 匹配 src/backup.rs 中的暂存孤儿命名 tmp_<digits>_<digits>_<managed>
  if Copy(LowerName, 1, 4) = 'tmp_' then
  begin
    Rest := Copy(LowerName, 5, Length(LowerName) - 4);
    Sep1 := Pos('_', Rest);
    if Sep1 <= 1 then
    begin
      Result := False;
      Exit;
    end;
    Part1 := Copy(Rest, 1, Sep1 - 1);
    Rest := Copy(Rest, Sep1 + 1, Length(Rest) - Sep1);
    Sep2 := Pos('_', Rest);
    if (Sep2 <= 1) or (not IsDigits(Part1)) or (not IsDigits(Copy(Rest, 1, Sep2 - 1))) then
    begin
      Result := False;
      Exit;
    end;
    LowerName := Copy(Rest, Sep2 + 1, Length(Rest) - Sep2);
  end;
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
  if (not DirExists(SubDir)) or IsReparsePoint(SubDir) then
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
    try
      repeat
        if (FindRec.Attributes and FILE_ATTRIBUTE_DIRECTORY) = 0 then
        begin
          Result := True;
          Break;
        end;
      until not FindNext(FindRec);
    finally
      FindClose(FindRec);
    end;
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
  if IsUnsafeRootDir(CleanDir) or (not DirExists(CleanDir)) or IsReparsePoint(CleanDir) then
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
  DeleteFile(AddBackslash(CleanDir) + '.litepaste-orphan-assets.dpapi');
  DeleteFile(AddBackslash(CleanDir) + '.litepaste-managed-root');
  DeleteMatchingFiles(CleanDir, 'litepaste.db.corrupt-*');
  DeleteFile(AddBackslash(CleanDir) + 'data_root.txt');
  DeleteFile(AddBackslash(CleanDir) + 'data_root.pending.dpapi');
  DeleteFile(AddBackslash(CleanDir) + 'data_root.volume.dpapi');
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

procedure PurgeCustomRootFromPointer(const PointerPath: String);
var
  CustomDir: String;
begin
  if FileExists(PointerPath) and ReadUtf8TextFile(PointerPath, CustomDir) then
  begin
    CustomDir := Trim(CustomDir);
    if (CustomDir <> '') and DirExists(CustomDir) then
      SafeRemoveManagedDataDir(CustomDir, True);
  end;
end;

procedure CleanupAppAutostartValue();
var
  RunVal, LowerRun, ExeLower, QuotedExe: String;
begin
  if not RegQueryStringValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', 'LitePaste', RunVal) then
    Exit;
  LowerRun := Lowercase(Trim(RunVal));
  ExeLower := Lowercase(AddBackslash(ExpandConstant('{app}')) + 'litepaste.exe');
  QuotedExe := '"' + ExeLower + '"';
  // 仅当启动项指向本次卸载目录的 litepaste.exe 时才移除，避免误删其他便携副本的自启项
  if (LowerRun = QuotedExe) or (Copy(LowerRun, 1, Length(QuotedExe) + 1) = QuotedExe + ' ') or
     (LowerRun = ExeLower) or (Copy(LowerRun, 1, Length(ExeLower) + 1) = ExeLower + ' ') then
    RegDeleteValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', 'LitePaste');
end;

procedure PurgePersonalDataIfConfirmed();
var
  LocalAppData, BootstrapParent, DefaultDataDir, DefaultConfigDir: String;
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

  // 检查是否配置了自定义数据目录（UTF-8 解码 + 强制 RequireDbMarker=True 校验归属指纹）
  PurgeCustomRootFromPointer(AddBackslash(DefaultDataDir) + 'data_root.txt');
  PurgeCustomRootFromPointer(AddBackslash(BootstrapParent) + 'data_root.txt');

  SafeRemoveManagedDataDir(DefaultDataDir, False);
  SafeRemoveManagedDataDir(BootstrapParent, False);

  if DirExists(DefaultConfigDir) and (not IsReparsePoint(DefaultConfigDir)) then
  begin
    DeleteFile(AddBackslash(DefaultConfigDir) + 'ocr_api_key.dpapi');
    DeleteFile(AddBackslash(DefaultConfigDir) + 'trusted_ecopaste_roots.dpapi');
    // 刻意保留 machine_policy.dpapi / machine_policy.staged.dpapi / machine_policy.rollback.dpapi
    // （本机防绕过权威安全策略，与 src/secrets.rs 及 src/backup.rs 失败闭锁语义保持一致）
    DelTree(AddBackslash(DefaultConfigDir) + 'diagnostics', True, True, True);
    RemoveDir(DefaultConfigDir);
  end;

  RemoveDir(BootstrapParent);
  RemoveDir(AddBackslash(LocalAppData) + 'LitePaste');
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
  begin
    CleanupAppAutostartValue();
    PurgePersonalDataIfConfirmed();
  end;
end;

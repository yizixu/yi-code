#ifndef AppVersion
  #error "缺少 AppVersion 定义"
#endif
#ifndef RepoRoot
  #define RepoRoot ".."
#endif
#ifndef SiteUrl
  #define SiteUrl "https://github.com/yizixu/yi-code"
#endif

[Setup]
AppId={{8B6E4A72-3D91-4C5E-9A2B-7F1E6C8D40A1}
AppName=yi-code
AppVersion={#AppVersion}
AppVerName=yi-code {#AppVersion}
AppPublisher=yi-code
AppPublisherURL={#SiteUrl}
AppSupportURL={#SiteUrl}
AppUpdatesURL={#SiteUrl}/#release
DefaultDirName={localappdata}\Programs\yi-code
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
OutputDir={#RepoRoot}\.local\website
OutputBaseFilename=yi-code-Setup-{#AppVersion}
SetupIconFile={#RepoRoot}\assets\yi-code.ico
UninstallDisplayIcon={app}\yi-code.exe
UninstallDisplayName=yi-code
ChangesEnvironment=yes
CloseApplications=yes
RestartApplications=no
AllowNoIcons=yes

[Languages]
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "addtopath"; Description: "将 yi 命令添加到当前用户 PATH"; GroupDescription: "命令行集成:"

[Files]
Source: "{#RepoRoot}\target\release\yi-code.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoRoot}\target\release\yi.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\yi-code"; Filename: "{app}\yi-code.exe"; WorkingDir: "{app}"; Comment: "yi-code 多智能体开发工作台"
Name: "{autodesktop}\yi-code"; Filename: "{app}\yi-code.exe"; WorkingDir: "{app}"; Comment: "yi-code 多智能体开发工作台"; Tasks: desktopicon

[Run]
Filename: "{app}\yi-code.exe"; Description: "{cm:LaunchProgram,yi-code}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
Type: files; Name: "{app}\.yi-code-update\workbench.bak"
Type: files; Name: "{app}\.yi-code-update\cli.bak"
Type: files; Name: "{app}\.yi-code-update\workbench.new"
Type: files; Name: "{app}\.yi-code-update\cli.new"
Type: dirifempty; Name: "{app}\.yi-code-update"

[Code]
function NormalizePathEntry(const Value: String): String;
var
  S: String;
begin
  S := Trim(Value);
  if (Length(S) >= 2) and (S[1] = '"') and (S[Length(S)] = '"') then
    S := Trim(Copy(S, 2, Length(S) - 2));
  Result := RemoveBackslashUnlessRoot(S);
end;

function PathContainsEntry(const PathList, Target: String): Boolean;
var
  Remaining, Entry, NormalizedTarget: String;
  SepPos: Integer;
begin
  Result := False;
  NormalizedTarget := NormalizePathEntry(Target);
  if NormalizedTarget = '' then
    Exit;
  Remaining := PathList;
  while Remaining <> '' do
  begin
    SepPos := Pos(';', Remaining);
    if SepPos > 0 then
    begin
      Entry := Copy(Remaining, 1, SepPos - 1);
      Remaining := Copy(Remaining, SepPos + 1, Length(Remaining));
    end
    else
    begin
      Entry := Remaining;
      Remaining := '';
    end;
    if CompareText(NormalizePathEntry(Entry), NormalizedTarget) = 0 then
    begin
      Result := True;
      Exit;
    end;
  end;
end;

procedure AddAppDirToUserPath(const AppDir: String);
var
  CurrentPath, NewPath: String;
begin
  if not RegQueryStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', CurrentPath) then
    CurrentPath := '';
  if PathContainsEntry(CurrentPath, AppDir) then
    Exit;
  if Trim(CurrentPath) = '' then
    NewPath := AppDir
  else if CurrentPath[Length(CurrentPath)] = ';' then
    NewPath := CurrentPath + AppDir
  else
    NewPath := CurrentPath + ';' + AppDir;
  RegWriteExpandStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', NewPath);
end;

procedure RemoveAppDirFromUserPath(const AppDir: String);
var
  CurrentPath, Remaining, Entry, NormalizedTarget, NewPath: String;
  SepPos: Integer;
  Removed: Boolean;
begin
  if not RegQueryStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', CurrentPath) then
    Exit;
  NormalizedTarget := NormalizePathEntry(AppDir);
  if NormalizedTarget = '' then
    Exit;
  Remaining := CurrentPath;
  NewPath := '';
  Removed := False;
  while Remaining <> '' do
  begin
    SepPos := Pos(';', Remaining);
    if SepPos > 0 then
    begin
      Entry := Copy(Remaining, 1, SepPos - 1);
      Remaining := Copy(Remaining, SepPos + 1, Length(Remaining));
    end
    else
    begin
      Entry := Remaining;
      Remaining := '';
    end;
    if CompareText(NormalizePathEntry(Entry), NormalizedTarget) = 0 then
      Removed := True
    else if Trim(Entry) <> '' then
    begin
      if NewPath = '' then
        NewPath := Entry
      else
        NewPath := NewPath + ';' + Entry;
    end;
  end;
  if not Removed then
    Exit;
  if NewPath = '' then
    RegDeleteValue(HKEY_CURRENT_USER, 'Environment', 'Path')
  else
    RegWriteExpandStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', NewPath);
end;

function HasCmdSwitch(const Name: String): Boolean;
var
  I: Integer;
  Param: String;
begin
  Result := False;
  for I := 1 to ParamCount do
  begin
    Param := ParamStr(I);
    if (CompareText(Param, '/' + Name) = 0) or
       (CompareText(Param, '-' + Name) = 0) or
       (CompareText(Param, '--' + Name) = 0) then
    begin
      Result := True;
      Exit;
    end;
  end;
end;

function GetUserRootDir(): String;
var
  EnvLocalAppData: String;
begin
  EnvLocalAppData := Trim(GetEnv('LOCALAPPDATA'));
  if EnvLocalAppData <> '' then
    Result := AddBackslash(RemoveBackslashUnlessRoot(EnvLocalAppData)) + 'yi-code'
  else
    Result := ExpandConstant('{localappdata}\yi-code');
end;

function GetUserDataDir(): String;
begin
  Result := AddBackslash(GetUserRootDir()) + 'data';
end;

procedure MaybeCleanUserData();
var
  DataDir: String;
  ShouldClean: Boolean;
  Attempt: Integer;
begin
  DataDir := GetUserDataDir();
  if not DirExists(DataDir) then
    Exit;

  if HasCmdSwitch('CLEANDATA') then
    ShouldClean := True
  else if HasCmdSwitch('KEEPDATA') or UninstallSilent() then
    ShouldClean := False
  else
    ShouldClean := MsgBox(
      '是否同时清理 yi-code 的本地用户数据？' + #13#10 +
      '目录：' + DataDir + #13#10#13#10 +
      '选择“否”将保留您的项目配置、会话记录、Bot 和记忆（默认保留）。' + #13#10 +
      '选择“是”将删除上述应用数据目录（不会影响您的代码仓库与其他内容）。',
      mbConfirmation,
      MB_YESNO or MB_DEFBUTTON2
    ) = IDYES;

  if not ShouldClean then
    Exit;

  DeleteFile(AddBackslash(DataDir) + 'ui_state.json');
  for Attempt := 1 to 5 do
  begin
    if DelTree(DataDir, True, True, True) then
      Break;
    Sleep(250);
  end;
  RemoveDir(GetUserRootDir());
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('addtopath') then
    AddAppDirToUserPath(ExpandConstant('{app}'));
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    RemoveAppDirFromUserPath(ExpandConstant('{app}'));
    MaybeCleanUserData();
  end;
end;

; 同一安装标识用于两套架构，支持覆盖现有的按用户安装。
[Setup]
AppId={#AppId}
AppName={#AppName}
AppVersion={#AppVersion}
VersionInfoVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\{#AppName}
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\tabtile.exe
PrivilegesRequired=lowest
SetupArchitecture=x86
ArchitecturesAllowed={#Architecture}
ArchitecturesInstallIn64BitMode={#Architecture}
CloseApplications=yes
CloseApplicationsFilter=tabtile.exe,tabtile-settings.exe
RestartApplications=no
Compression=lzma2
SolidCompression=yes

[Files]
Source: "{#Payload}\tabtile.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Payload}\tabtile-settings.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Payload}\THIRD-PARTY-LICENSES"; DestDir: "{app}"
Source: "{#Payload}\LICENSE"; DestDir: "{app}"
Source: "{#Payload}\NOTICE"; DestDir: "{app}"

[Icons]
Name: "{userprograms}\{#AppName}"; Filename: "{app}\tabtile.exe"; WorkingDir: "{app}"

[Run]
Filename: "{app}\tabtile.exe"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: postinstall nowait skipifsilent unchecked

[Code]
// 只关闭当前用户、当前会话中从安装目录启动的两个产品进程。
// 先请求有窗口的进程正常退出，托盘常驻等仍在运行时按核验过的 PID 结束。
// 两个进程都已退出时返回 True，核验或退出失败时返回 False。
function CloseInstalledProcesses: Boolean;
var
  Command: String;
  ResultCode: Integer;
begin
  Result := True;
  if not DirExists(ExpandConstant('{app}')) then
    Exit;

  Command := '-NoLogo -NoProfile -NonInteractive -Command "& {' +
    '$ErrorActionPreference=''Stop''; ' +
    '$root=(Get-Location).ProviderPath; ' +
    '$names=@(''tabtile-settings.exe'',''tabtile.exe''); ' +
    '$paths=@($names | ForEach-Object { Join-Path $root $_ }); ' +
    '$session=(Get-Process -Id $PID).SessionId; ' +
    '$sid=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value; ' +
    '$entries=Get-CimInstance Win32_Process -Filter (''SessionId='' + $session) | ' +
    'Where-Object Name -in $names | Sort-Object { $_.Name -eq $names[0] } -Descending; ' +
    'foreach ($entry in $entries) {' +
    'if (!$entry.ExecutablePath) { throw ''Could not verify product process path'' }; ' +
    'if ($entry.ExecutablePath -notin $paths) { continue }; ' +
    'if ((Invoke-CimMethod -InputObject $entry -MethodName GetOwnerSid).Sid -ne $sid) { throw ''Could not verify product process owner'' }; ' +
    '$p=Get-Process -Id $entry.ProcessId -ErrorAction SilentlyContinue; ' +
    'if (!$p) { continue }; ' +
    '$null=$p.Handle; if ($p.Path -ne $entry.ExecutablePath) { throw ''Process path changed'' }; ' +
    'if (!($p.CloseMainWindow() -and $p.WaitForExit(2000))) {' +
    '$p.Kill(); if (!$p.WaitForExit(5000)) { throw ''Product process still running'' } }; ' +
    'Write-Output (''Stopped PID '' + $entry.ProcessId + '' at '' + $entry.ExecutablePath) }; exit 0 }"';
  Result := ExecAndLogOutputWithNativeSysDir(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    Command, ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ResultCode, nil) and
    (ResultCode = 0);
end;

// Restart Manager 无法关闭托盘常驻进程时会中止静默覆盖，因此先关闭安装目录中的实例。
// 关闭失败时返回错误信息，安装器会在写入文件前停止。
function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if not CloseInstalledProcesses then
    Result := 'Could not close TabTile processes in the installation directory.';
end;

// 卸载时清理产品创建的当前用户登录项，保留用户配置和日志。
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then begin
    if not CloseInstalledProcesses then
      RaiseException('Could not close TabTile processes in the installation directory.');
    if RegValueExists(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'TabTile') and
      not RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'TabTile') then
      RaiseException('Could not remove the TabTile startup entry.');
  end;
end;

#ifndef PayloadDir
  #error PayloadDir must be supplied
#endif
#ifndef OutputDir
  #error OutputDir must be supplied
#endif

[Setup]
#ifdef ValidationRoot
AppId=Clippings.Rust.Validation
AppName=clippings validation
#else
AppId=Clippings.Rust.1
AppName=clippings
#endif
AppVersion=1.0.1
AppVerName=clippings 1.0.1
VersionInfoVersion=1.0.1.0
AppPublisher=yarticann
DefaultDirName={code:InstallDirectory}
UsePreviousAppDir=no
DisableDirPage=yes
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=no
RestartApplications=no
#ifdef ValidationRoot
AppMutex=Local\clippings-validation-installer-test
#else
AppMutex=Local\clippings-1.0,Local\ReplayShelf
#endif
SetupIconFile=..\assets\clippings.ico
UninstallDisplayIcon={app}\clippings.exe
UninstallFilesDir={app}\clippings-1.0-uninstall
OutputDir={#OutputDir}
OutputBaseFilename=clippings-1.0.1-setup
WizardStyle=modern
Compression=lzma2/fast
SolidCompression=yes

[Tasks]
#ifndef ValidationRoot
Name: desktopicon; Description: "Create a desktop shortcut"; Flags: unchecked
#endif

[Files]
Source: "{#PayloadDir}\clippings.exe"; DestDir: "{app}"; Flags: ignoreversion uninsneveruninstall; Check: HasLegacyBackup
Source: "{#PayloadDir}\clippings.exe"; DestDir: "{app}"; Flags: ignoreversion; Check: NotLegacyTarget
Source: "{#PayloadDir}\avcodec-63.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\avdevice-63.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\avfilter-12.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\avformat-63.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\avutil-61.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\swresample-7.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\swscale-10.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\SDL2.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\vcruntime140.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\ffmpeg-mf.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\ffprobe.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\ffplay.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\clippings-1.0-docs\*"; DestDir: "{app}\clippings-1.0-docs"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
#ifndef ValidationRoot
Name: "{userprograms}\clippings 1.0"; Filename: "{app}\clippings.exe"; WorkingDir: "{app}"; Check: StartShortcutNeeded
Name: "{userdesktop}\clippings 1.0"; Filename: "{app}\clippings.exe"; WorkingDir: "{app}"; Tasks: desktopicon
#endif

[Code]
var
  ReplacingLegacy, SetupCompleted: Boolean;
function GetFileAttributesW(lpFileName: String): LongWord;
  external 'GetFileAttributesW@kernel32.dll stdcall';
function MoveFileExW(oldName, newName: String; flags: LongWord): Boolean;
  external 'MoveFileExW@kernel32.dll stdcall';

function LegacyDirectory: String;
begin
#ifdef ValidationRoot
  Result := '{#ValidationRoot}\ReplayShelf';
#else
  Result := ExpandConstant('{localappdata}\ReplayShelf');
#endif
end;
function FreshDirectory: String;
begin
#ifdef ValidationRoot
  Result := '{#ValidationRoot}\Fresh';
#else
  Result := ExpandConstant('{localappdata}\Programs\clippings');
#endif
end;
function RecoveryDirectory: String;
begin
#ifdef ValidationRoot
  Result := '{#ValidationRoot}\Recovery';
#else
  Result := ExpandConstant('{localappdata}\clippings-1.0-recovery');
#endif
end;
function VersionOf(const FileName: String): String;
begin
  Result := '';
  GetVersionNumbersString(FileName, Result);
end;
function NoReparseAncestors(path: String): Boolean; forward;
function InstallDirectory(Param: String): String;
var v: String;
begin
  if not NoReparseAncestors(LegacyDirectory + '\clippings.exe') then begin
    Result := LegacyDirectory;
    exit;
  end;
  v := VersionOf(LegacyDirectory + '\clippings.exe');
  if (v = '0.58.0.0') or
     (((v = '1.0.0.0') or (v = '1.0.1.0')) and FileExists(RecoveryDirectory + '\clippings-0.58.exe')) then
    Result := LegacyDirectory
  else Result := FreshDirectory;
end;
function NotLegacyTarget: Boolean;
begin
  Result := CompareText(ExpandConstant('{app}'), LegacyDirectory) <> 0;
end;
function HasLegacyBackup: Boolean;
begin
  Result := (not NotLegacyTarget) and FileExists(RecoveryDirectory + '\clippings-0.58.exe');
end;
function NoReparseAncestors(path: String): Boolean;
var attrs: LongWord; parent: String;
begin
  Result := False;
  while Length(path) > 3 do begin
    attrs := GetFileAttributesW(path);
    if (attrs <> $FFFFFFFF) and ((attrs and $400) <> 0) then exit;
    parent := ExtractFileDir(path);
    if (parent = '') or (parent = path) then exit;
    path := parent;
  end;
  Result := True;
end;
function StartShortcutNeeded: Boolean;
begin
  { The legacy shortcut already points at the upgraded executable. }
  Result := NotLegacyTarget;
end;
function PrepareToInstall(var NeedsRestart: Boolean): String;
var target, expected, exe, backup, names, name, item: String;
    separator: Integer; ownInstall: Boolean;
begin
  Result := '';
  target := ExpandFileName(ExpandConstant('{app}'));
  expected := ExpandFileName(InstallDirectory(''));
  if (CompareText(target, expected) <> 0) or
     (not NoReparseAncestors(target)) or
     (not NoReparseAncestors(RecoveryDirectory + '\clippings-0.58.exe')) or
     (not NoReparseAncestors(target + '\clippings.exe')) then begin
    Result := 'Installation paths are unsafe or have been overridden. No files were changed.';
    exit;
  end;
  exe := target + '\clippings.exe';
  backup := RecoveryDirectory + '\clippings-0.58.exe';
  ownInstall := ((VersionOf(exe) = '1.0.0.0') or (VersionOf(exe) = '1.0.1.0')) and
    (NotLegacyTarget or FileExists(backup));
  if FileExists(exe) and (not ownInstall) then begin
    if NotLegacyTarget or (VersionOf(exe) <> '0.58.0.0') then begin
      Result := 'An unrecognized executable exists at the destination. Installation stopped.';
      exit;
    end;
  end;
  begin
    names := 'avcodec-63.dll|avdevice-63.dll|avfilter-12.dll|avformat-63.dll|avutil-61.dll|swresample-7.dll|swscale-10.dll|vcruntime140.dll|SDL2.dll|ffmpeg.exe|ffmpeg-mf.exe|ffprobe.exe|ffplay.exe|clippings-1.0-docs|clippings-1.0-uninstall';
    names := names + '|';
    while Length(names) > 0 do begin
      separator := Pos('|', names);
      item := Copy(names, 1, separator - 1);
      Delete(names, 1, separator);
      name := target + '\' + item;
      if not NoReparseAncestors(name) then begin
        Result := 'A destination is a reparse point. Installation stopped.'; exit;
      end;
      if (not ownInstall) and (FileExists(name) or DirExists(name)) then begin
        Result := 'A file or folder would be overwritten: ' + name + '. Installation stopped.';
        exit;
      end;
    end;
  end;
  if (not NotLegacyTarget) and (VersionOf(exe) = '0.58.0.0') then begin
    if not ForceDirectories(RecoveryDirectory) then begin
      Result := 'Could not create application recovery folder.'; exit;
    end;
    if FileExists(backup) then begin
      if CompareText(GetSHA256OfFile(exe), GetSHA256OfFile(backup)) <> 0 then begin
        Result := 'Existing legacy recovery executable differs. Installation stopped.'; exit;
      end;
    end else if not CopyFile(exe, backup, True) then begin
      Result := 'Could not back up the legacy executable. Installation stopped.'; exit;
    end;
    if CompareText(GetSHA256OfFile(exe), GetSHA256OfFile(backup)) <> 0 then begin
      Result := 'Legacy executable backup verification failed.'; exit;
    end;
    ReplacingLegacy := True;
  end;
end;
procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssDone then SetupCompleted := True;
end;
procedure DeinitializeSetup;
var exe, backup, temp: String;
begin
  if SetupCompleted or (not ReplacingLegacy) then exit;
  exe := ExpandConstant('{app}\clippings.exe');
  backup := RecoveryDirectory + '\clippings-0.58.exe';
  temp := exe + '.restore-pending';
  if (not NoReparseAncestors(exe)) or (not NoReparseAncestors(backup)) or
     (not FileExists(backup)) or FileExists(temp) then exit;
  if FileExists(exe) and (VersionOf(exe) <> '1.0.0.0') and (VersionOf(exe) <> '1.0.1.0') then exit;
  if CopyFile(backup, temp, True) then
    if CompareText(GetSHA256OfFile(temp), GetSHA256OfFile(backup)) = 0 then
      MoveFileExW(temp, exe, $1 or $8);
end;
function InitializeUninstall: Boolean;
begin
  Result := NoReparseAncestors(ExpandConstant('{app}')) and
    NoReparseAncestors(ExpandConstant('{app}\clippings.exe')) and
    NoReparseAncestors(ExpandConstant('{app}\clippings-1.0-docs')) and
    NoReparseAncestors(ExpandConstant('{app}\clippings-1.0-uninstall')) and
    NoReparseAncestors(RecoveryDirectory + '\clippings-0.58.exe');
  if not Result then
    MsgBox('An installation path has changed to a reparse point. Uninstall stopped for safety.', mbError, MB_OK);
end;
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var exe, backup, temp, command: String;
begin
  if CurUninstallStep <> usUninstall then exit;
  exe := ExpandConstant('{app}\clippings.exe');
  if RegQueryStringValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run',
     'clippings 1.0', command) and (CompareText(command, '"' + exe + '"') = 0) then
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'clippings 1.0');
  if RegQueryStringValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run',
     'clippings', command) and (CompareText(command, '"' + exe + '"') = 0) then
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'clippings');
  backup := RecoveryDirectory + '\clippings-0.58.exe';
  if (CompareText(ExpandConstant('{app}'), LegacyDirectory) <> 0) or
     (not FileExists(backup)) then exit;
  if (VersionOf(exe) <> '1.0.0.0') and (VersionOf(exe) <> '1.0.1.0') then begin
    MsgBox('The installed executable changed. The recovery copy has been retained.', mbInformation, MB_OK);
    exit;
  end;
  temp := exe + '.restore-pending';
  if FileExists(temp) or (not CopyFile(backup, temp, True)) then begin
    MsgBox('Could not prepare the legacy executable. The recovery copy has been retained.', mbError, MB_OK);
    exit;
  end;
  if CompareText(GetSHA256OfFile(temp), GetSHA256OfFile(backup)) <> 0 then begin
    MsgBox('Recovery verification failed. The recovery copy has been retained.', mbError, MB_OK);
    exit;
  end;
  if not MoveFileExW(temp, exe, $1 or $8) then
    MsgBox('Could not restore the legacy executable. The recovery copy has been retained.', mbError, MB_OK);
end;

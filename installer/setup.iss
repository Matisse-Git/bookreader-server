; BookReader Server installer (Inno Setup 6). CI builds it with:
;   ISCC /DMyAppVersion=0.1.0 installer\setup.iss
#ifndef MyAppVersion
  #define MyAppVersion "0.0.0"
#endif
#define MyAppName "BookReader Server"
#define MyExe "bookreader-server.exe"
#define MyTray "bookreader-tray.exe"
#define MyUrl "http://localhost:7878/"

[Setup]
AppId={{6E0B7C2A-4F1D-4B8E-9A3C-B00C2EADE7A1}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher=BookReader
AppPublisherURL=https://github.com/Matisse-Git/bookreader-server
AppSupportURL=https://github.com/Matisse-Git/bookreader-server/issues
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=BookReaderServerSetup-{#MyAppVersion}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=no
UninstallDisplayName={#MyAppName}
UninstallDisplayIcon={app}\{#MyTray}
SetupIconFile=BookReader.ico
MinVersion=10.0

[Tasks]
Name: "desktopicon"; Description: "Put BookReader Server on the desktop"; Flags: unchecked

[Registry]
; The program adds itself to "start when you sign in" the first time it opens; uninstalling removes that.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "BookReader Server"; Flags: uninsdeletevalue
Root: HKCU; Subkey: "Software\BookReader Server"; ValueType: none; Flags: uninsdeletekey

[Files]
Source: "..\target\release\{#MyExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\{#MyTray}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\dist\pdfium.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[INI]
Filename: "{app}\Reset Password.url"; Section: "InternetShortcut"; Key: "URL"; String: "{#MyUrl}reset"

[InstallDelete]
; 0.1.1 and earlier: the Start menu item opened the page; now it opens the program.
Type: files; Name: "{app}\BookReader Server.url"

[Icons]
Name: "{group}\BookReader Server"; Filename: "{app}\{#MyTray}"; Parameters: "--open"; Comment: "Starts the server and shows its status page"
Name: "{autodesktop}\BookReader Server"; Filename: "{app}\{#MyTray}"; Parameters: "--open"; Tasks: desktopicon
Name: "{group}\Reset Password"; Filename: "{app}\Reset Password.url"

[Run]
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""{#MyAppName}"""; Flags: runhidden; StatusMsg: "Allowing iPhone and iPad on your home network..."
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""{#MyAppName}"" dir=in action=allow program=""{app}\{#MyExe}"" enable=yes profile=private"; Flags: runhidden
Filename: "{app}\{#MyExe}"; Parameters: "service install"; Flags: runhidden; StatusMsg: "Starting the server..."
Filename: "{app}\{#MyExe}"; Parameters: "service start"; Flags: runhidden
Filename: "{#MyUrl}"; Description: "Open BookReader Server to finish setup"; Flags: postinstall shellexec nowait skipifsilent

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM {#MyTray}"; Flags: runhidden; RunOnceId: "CloseTray"
Filename: "{app}\{#MyExe}"; Parameters: "service uninstall"; Flags: runhidden; RunOnceId: "RemoveService"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""{#MyAppName}"""; Flags: runhidden; RunOnceId: "RemoveFirewall"

[UninstallDelete]
Type: files; Name: "{app}\BookReader Server.url"
Type: files; Name: "{app}\Reset Password.url"

[Code]
function DataDir(): String;
begin
  Result := ExpandConstant('{commonappdata}\BookReader Server');
end;

// Stop the running service before its files are replaced (upgrades and in-page updates).
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
  Exe: String;
begin
  Result := '';
  Exe := ExpandConstant('{app}\{#MyExe}');
  // Close the icon too, or its program file can't be replaced; the server reopens it when it starts.
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM {#MyTray}', '', SW_HIDE, ewWaitUntilTerminated, Code);
  if FileExists(Exe) then
    Exec(Exe, 'service stop', '', SW_HIDE, ewWaitUntilTerminated, Code)
  else
    Exec(ExpandConstant('{sys}\sc.exe'), 'stop BookReaderServer', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Sleep(1000);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if (CurUninstallStep = usPostUninstall) and DirExists(DataDir()) and not UninstallSilent() then
  begin
    if MsgBox('Also delete your reading progress, edits, settings and backups?' + #13#10#13#10 +
              'They are in ' + DataDir() + '. Keep them if you might install BookReader Server again. ' +
              'Your book files are never touched.', mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
      DelTree(DataDir(), True, True, True);
  end;
end;

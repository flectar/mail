; Compile with Inno Setup 6 after staging target/package/windows.
#ifndef AppVersion
  #error AppVersion must be supplied
#endif
#ifndef NativeVersion
  #error NativeVersion must be supplied
#endif
#ifndef Arch
  #error Arch must be supplied: x64 or arm64
#endif
; x64compatible also admits Arm64 Windows 11, which runs x64 apps under
; emulation; the arm64 installer is native there.
#if Arch == "x64"
  #define Architectures "x64compatible"
#elif Arch == "arm64"
  #define Architectures "arm64"
#else
  #error Arch must be x64 or arm64
#endif

[Setup]
AppId={{B3F4C53F-77C7-4639-9938-C01A21F4A0B9}
AppName=Flectar Mail
AppVersion={#AppVersion}
VersionInfoVersion={#NativeVersion}
AppPublisher=Flectar
AppPublisherURL=https://flectar.com
DefaultDirName={localappdata}\Programs\Flectar Mail
PrivilegesRequired=lowest
ArchitecturesAllowed={#Architectures}
ArchitecturesInstallIn64BitMode={#Architectures}
MinVersion=10.0
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\flectar-mail.exe
SetupIconFile=..\..\resources\app-icon\flectar-mail.ico
OutputDir=..\..\target
OutputBaseFilename=flectar-mail-windows-{#Arch}-setup
Compression=lzma2
SolidCompression=yes
; The library of the Windows-style look is the app built again, and most of
; its bytes are the program's. The compressor finds them only while the
; program's start is still in its dictionary, so the dictionary is larger
; than either file. The Windows job checks that it still is. Setup then
; takes this much memory while it installs, and the compiler, a 32-bit
; program, compresses in a process of its own to have the memory.
LZMADictionarySize=262144
LZMAUseSeparateProcess=yes
WizardStyle=modern
CloseApplications=yes
; Tell Windows about the mail link handler below on install and uninstall.
ChangesAssociations=yes

[Files]
Source: "..\..\target\package\windows\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

; Offered as the default email app in Settings > Apps > Default apps. Only
; the user can make it the default, so the shared mailto key is left alone.
; The link is the whole command line after the option, as
; src/mailto_links.rs requires. src/default_email_app.rs writes the same
; layout under other names for the portable build.
[Registry]
Root: HKA; Subkey: "Software\Classes\FlectarMail.Url.mailto"; ValueType: string; ValueName: ""; ValueData: "Flectar Mail email link"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\FlectarMail.Url.mailto"; ValueType: string; ValueName: "FriendlyTypeName"; ValueData: "Flectar Mail email link"
Root: HKA; Subkey: "Software\Classes\FlectarMail.Url.mailto\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\flectar-mail.exe"",0"
Root: HKA; Subkey: "Software\Classes\FlectarMail.Url.mailto\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\flectar-mail.exe"" --mailto ""%1"""
Root: HKA; Subkey: "Software\Clients\Mail\Flectar Mail"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Clients\Mail\Flectar Mail\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "Flectar Mail"
Root: HKA; Subkey: "Software\Clients\Mail\Flectar Mail\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "Native, offline-first email client"
Root: HKA; Subkey: "Software\Clients\Mail\Flectar Mail\Capabilities"; ValueType: string; ValueName: "ApplicationIcon"; ValueData: """{app}\flectar-mail.exe"",0"
Root: HKA; Subkey: "Software\Clients\Mail\Flectar Mail\Capabilities\URLAssociations"; ValueType: string; ValueName: "mailto"; ValueData: "FlectarMail.Url.mailto"
Root: HKA; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "Flectar Mail"; ValueData: "Software\Clients\Mail\Flectar Mail\Capabilities"; Flags: uninsdeletevalue
; Windows that open links belong to the app's taskbar button.
Root: HKA; Subkey: "Software\Classes\FlectarMail.Url.mailto"; ValueType: string; ValueName: "AppUserModelID"; ValueData: "Flectar.FlectarMail"

; New-mail notifications: the class Windows starts the app through when a
; notification or one of its buttons is clicked, also after the app has quit.
; The Start menu shortcut below names it with the app id the toasts use; the
; app checks this command to tell the installed copy from a portable one.
; Both are in src/notifications/windows.rs.
Root: HKA; Subkey: "Software\Classes\CLSID\{{ED445996-CA23-4190-9817-4AABA2693036}"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\CLSID\{{ED445996-CA23-4190-9817-4AABA2693036}\LocalServer32"; ValueType: string; ValueName: ""; ValueData: """{app}\flectar-mail.exe"" --toast-activated"
; The app registers its app id for notifications itself, at every start, with
; a picture of the chosen icon. Setup only removes both with the app. The
; picture's folder also holds the app's cache and a portable copy's picture, so
; the rest of it stays.
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\Flectar.FlectarMail"; Flags: dontcreatekey uninsdeletekey

[UninstallDelete]
Type: files; Name: "{localappdata}\flectar-mail\notification-icon-Flectar.FlectarMail.png"

[Icons]
Name: "{userprograms}\Flectar Mail"; Filename: "{app}\flectar-mail.exe"; AppUserModelID: "Flectar.FlectarMail"; AppUserModelToastActivatorCLSID: "ED445996-CA23-4190-9817-4AABA2693036"

; The app starts again if Setup ended it, in the tray if that is where it was
; (src/autostart.rs). The box on the last page then stands for the window.
[Run]
Filename: "{app}\flectar-mail.exe"; Parameters: "--in-tray"; Flags: nowait; Check: WasInTray
Filename: "{app}\flectar-mail.exe"; Flags: nowait; Check: WasOpen and WizardSilent
Filename: "{app}\flectar-mail.exe"; Description: "Open Flectar Mail"; Flags: nowait postinstall skipifsilent; Check: not WasInTray
Filename: "{app}\flectar-mail.exe"; Description: "Open Flectar Mail"; Flags: nowait postinstall skipifsilent unchecked; Check: WasInTray

[Code]
// Setup and Uninstall end the running app before they touch its files. Windows'
// Restart Manager, which Setup uses by itself, can't do it for versions up to
// 0.1.0-beta.2 (#1722). They agree to end and don't, and as it closes their
// helper windows they go on without a tray icon and can't be opened again. It
// could only stop them by force, and a message being written would be lost. So
// this asks the app itself, which then saves what is open as it does on Quit.
// Restart Manager still finds the app and other programs that use its files,
// and shows them on the page before the installation.
const
  // An app that quits gives waiting messages ten seconds to leave.
  END_LIMIT = 30000;
  ANSWER_LIMIT = 15000;
  MENU_LIMIT = 5000;
  WM_NULL = $0000;
  WM_QUERYENDSESSION = $0011;
  WM_ENDSESSION = $0016;
  WM_CONTEXTMENU = $007B;
  WM_KEYDOWN = $0100;
  // The tray icon's message and number, as crates/i-slint-core has them.
  WM_TRAYICON = $8001;
  TRAY_ICON = 1;
  VK_RETURN = $0D;
  VK_UP = $26;
  ENDSESSION_CLOSEAPP = 1;
  SMTO_ABORTIFHUNG = 2;
  GWL_EXSTYLE = -20;
  WS_EX_TOOLWINDOW = $80;
  // The parent of windows that only take messages.
  HWND_MESSAGE = -3;
  PROCESS_TERMINATE = $0001;
  PROCESS_QUERY_LIMITED_INFORMATION = $1000;

type
  TProcessIds = array[0..4095] of DWORD;

var
  Open, InTray: Boolean;

function EnumProcesses(var Ids: TProcessIds; Size: DWORD; var Needed: DWORD): BOOL;
  external 'K32EnumProcesses@kernel32.dll stdcall';
function OpenProcess(Access: DWORD; Inherit: BOOL; Id: DWORD): THandle;
  external 'OpenProcess@kernel32.dll stdcall';
function CloseHandle(Handle: THandle): BOOL;
  external 'CloseHandle@kernel32.dll stdcall';
function TerminateProcess(Process: THandle; ExitCode: UINT): BOOL;
  external 'TerminateProcess@kernel32.dll stdcall';
function QueryFullProcessImageName(Process: THandle; Flags: DWORD; Name: String; var Size: DWORD): BOOL;
  external 'QueryFullProcessImageNameW@kernel32.dll stdcall';
function GetCurrentProcessId: DWORD;
  external 'GetCurrentProcessId@kernel32.dll stdcall';
function ProcessIdToSessionId(Id: DWORD; var Session: DWORD): BOOL;
  external 'ProcessIdToSessionId@kernel32.dll stdcall';
function NextWindow(Parent: Longint; After: HWND; ClassName, Title: LongWord): HWND;
  external 'FindWindowExW@user32.dll stdcall';
function NextWindowOfClass(Parent: Longint; After: HWND; ClassName: String; Title: LongWord): HWND;
  external 'FindWindowExW@user32.dll stdcall';
function GetWindowThreadProcessId(Window: HWND; var Id: DWORD): DWORD;
  external 'GetWindowThreadProcessId@user32.dll stdcall';
function IsWindowVisible(Window: HWND): BOOL;
  external 'IsWindowVisible@user32.dll stdcall';
function GetWindowLong(Window: HWND; Index: Integer): Longint;
  external 'GetWindowLongW@user32.dll stdcall';
function SendMessageTimeout(Window: HWND; Msg, WParam: LongWord; LParam: Longint; Flags, Limit: UINT; var Answer: DWORD): Longint;
  external 'SendMessageTimeoutW@user32.dll stdcall';

function Told(Option: String): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), Option) = 0 then
      Result := True;
end;

function WasInTray: Boolean;
begin
  Result := InTray and not Told('/NORESTARTAPPLICATIONS');
end;

function WasOpen: Boolean;
begin
  Result := Open and not Told('/NORESTARTAPPLICATIONS');
end;

// Whether the process runs the program in the folder that Setup or Uninstall
// works on. A portable copy runs another file, and stays.
function RunsOurProgram(Id: DWORD): Boolean;
var
  Process: THandle;
  Name: String;
  Size: DWORD;
begin
  Result := False;
  Process := OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, Id);
  if Process = 0 then
    Exit;
  Size := 1024;
  Name := StringOfChar(#0, Size);
  if QueryFullProcessImageName(Process, 0, Name, Size) then
    Result := CompareText(Copy(Name, 1, Size), ExpandConstant('{app}\flectar-mail.exe')) = 0;
  CloseHandle(Process);
end;

function OurProcesses: TArrayOfInteger;
var
  Ids: TProcessIds;
  Needed: DWORD;
  I, Count: Integer;
begin
  Count := 0;
  SetArrayLength(Result, 0);
  if not EnumProcesses(Ids, 4096 * 4, Needed) then
    Exit;
  for I := 0 to Needed div 4 - 1 do
    if (Ids[I] <> 0) and RunsOurProgram(Ids[I]) then
    begin
      Count := Count + 1;
      SetArrayLength(Result, Count);
      Result[Count - 1] := Ids[I];
    end;
end;

function BelongsTo(Window: HWND; Process: DWORD): Boolean;
var
  Id: DWORD;
begin
  Id := 0;
  GetWindowThreadProcessId(Window, Id);
  Result := Id = Process;
end;

function ChildOfClass(Parent: Longint; Process: DWORD; ClassName: String): HWND;
begin
  Result := NextWindowOfClass(Parent, 0, ClassName, 0);
  while (Result <> 0) and not BelongsTo(Result, Process) do
    Result := NextWindowOfClass(Parent, Result, ClassName, 0);
end;

function WindowOfClass(Process: DWORD; ClassName: String): HWND;
begin
  Result := ChildOfClass(0, Process, ClassName);
  // The tray icon's window up to 0.1.0-beta.1.
  if Result = 0 then
    Result := ChildOfClass(HWND_MESSAGE, Process, ClassName);
end;

// Whether the process has windows, and whether a person can see one.
procedure LookAtWindows(Process: DWORD; var Any, Visible: Boolean);
var
  Window: HWND;
begin
  Any := False;
  Visible := False;
  Window := NextWindow(0, 0, 0, 0);
  while Window <> 0 do
  begin
    if BelongsTo(Window, Process) then
    begin
      Any := True;
      if IsWindowVisible(Window) then
        if (GetWindowLong(Window, GWL_EXSTYLE) and WS_EX_TOOLWINDOW) = 0 then
          Visible := True;
    end;
    Window := NextWindow(0, Window, 0, 0);
  end;
end;

// Newer versions listen for an installer in a window of their own
// (src/closing.rs). Older ones only end from their tray menu, whose last entry
// is Quit in every language.
procedure AskToEnd(Process: DWORD);
var
  Window: HWND;
  Answer: DWORD;
  Waited: Integer;
begin
  Window := WindowOfClass(Process, 'FlectarMailSession');
  if Window <> 0 then
  begin
    Answer := 0;
    if (SendMessageTimeout(Window, WM_QUERYENDSESSION, 0, ENDSESSION_CLOSEAPP, SMTO_ABORTIFHUNG, ANSWER_LIMIT, Answer) <> 0) and (Answer <> 0) then
      SendMessageTimeout(Window, WM_ENDSESSION, 1, ENDSESSION_CLOSEAPP, SMTO_ABORTIFHUNG, ANSWER_LIMIT, Answer)
    else
      Log('Flectar Mail does not want to end now.');
    Exit;
  end;
  Window := WindowOfClass(Process, 'SlintSystemTrayWindow');
  if Window = 0 then
    Exit;
  // An app that hangs would open its menu once it goes on, with nobody there
  // to choose from it.
  if SendMessageTimeout(Window, WM_NULL, 0, 0, SMTO_ABORTIFHUNG, MENU_LIMIT, Answer) = 0 then
    Exit;
  PostMessage(Window, WM_TRAYICON, TRAY_ICON, WM_CONTEXTMENU);
  Waited := 0;
  while (WindowOfClass(Process, '#32768') = 0) and (Waited < MENU_LIMIT) do
  begin
    Sleep(50);
    Waited := Waited + 50;
  end;
  if WindowOfClass(Process, '#32768') <> 0 then
  begin
    PostMessage(Window, WM_KEYDOWN, VK_UP, 0);
    PostMessage(Window, WM_KEYDOWN, VK_RETURN, 0);
  end;
end;

// Another session's app shows no windows here, and stays.
procedure Stop(Id: DWORD);
var
  Process: THandle;
  Session, Ours: DWORD;
begin
  if not ProcessIdToSessionId(Id, Session) then
    Exit;
  if not ProcessIdToSessionId(GetCurrentProcessId, Ours) then
    Exit;
  if Session <> Ours then
    Exit;
  Process := OpenProcess(PROCESS_TERMINATE, False, Id);
  if Process <> 0 then
  begin
    TerminateProcess(Process, 0);
    CloseHandle(Process);
  end;
end;

function Running: Boolean;
var
  Ids: TArrayOfInteger;
begin
  Ids := OurProcesses;
  Result := GetArrayLength(Ids) > 0;
end;

// Ends the app and says whether nothing of it runs any more.
function EndTheApp: Boolean;
var
  Ids: TArrayOfInteger;
  I, Waited: Integer;
  Any, Visible: Boolean;
begin
  Ids := OurProcesses;
  for I := 0 to GetArrayLength(Ids) - 1 do
  begin
    LookAtWindows(Ids[I], Any, Visible);
    // The connection that an agent's app starts (src/agents/bridge.rs) has no
    // window and keeps nothing.
    if not Any then
      Stop(Ids[I])
    else
    begin
      Log(Format('Asking Flectar Mail (process %d) to end.', [Ids[I]]));
      Open := Open or Visible;
      InTray := not Open;
      AskToEnd(Ids[I]);
    end;
  end;
  Waited := 0;
  while Running and (Waited < END_LIMIT) do
  begin
    Sleep(100);
    Waited := Waited + 100;
  end;
  // An earlier Setup may have closed the window that the app gets its events
  // through. Then it neither ends nor shows itself any more.
  Ids := OurProcesses;
  for I := 0 to GetArrayLength(Ids) - 1 do
    if WindowOfClass(Ids[I], 'Winit Thread Event Target') = 0 then
    begin
      Log('Stopping Flectar Mail, which gets no events any more.');
      Stop(Ids[I]);
      Sleep(1000);
    end;
  Result := not Running;
  if not Result then
    Log('Flectar Mail still runs.');
end;

function RunningMessage(Id: TSetupMessageID): String;
begin
  Result := FmtMessage(SetupMessage(Id), ['Flectar Mail']);
end;

// A silent installation has nobody to ask. It stops here, with every file as
// it was, if the app doesn't end.
function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if WizardSilent and Running then
    if Told('/NOCLOSEAPPLICATIONS') or not EndTheApp then
      Result := RunningMessage(msgSetupAppRunningError);
end;

// The page before the installation lists the app and asks whether to close it.
function NextButtonClick(CurPageID: Integer): Boolean;
var
  Ended: Boolean;
begin
  Result := True;
  if (CurPageID <> wpPreparing) or WizardSilent then
    Exit;
  Ended := not Running;
  while not Ended do
  begin
    if WizardForm.PreparingYesRadio.Checked then
      Ended := EndTheApp;
    if not Ended then
    begin
      if MsgBox(RunningMessage(msgSetupAppRunningError), mbError, MB_OKCANCEL) <> IDOK then
      begin
        Result := False;
        Exit;
      end;
      Ended := not Running;
    end;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  // The person has said by now that the app may go.
  if CurUninstallStep = usAppMutexCheck then
    while Running and not EndTheApp do
      if SuppressibleMsgBox(RunningMessage(msgUninstallAppRunningError), mbError, MB_OKCANCEL, IDCANCEL) <> IDOK then
        Abort;
  // The app registers its own per-user sign-in entry; remove it with the app so
  // Windows does not keep a startup item that points at a deleted executable.
  if CurUninstallStep = usPostUninstall then
  begin
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'Flectar Mail');
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run', 'Flectar Mail');
  end;
end;

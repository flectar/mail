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
; A link to a message takes the same command.
Root: HKA; Subkey: "Software\Clients\Mail\Flectar Mail\Capabilities\URLAssociations"; ValueType: string; ValueName: "mid"; ValueData: "FlectarMail.Url.mailto"
; Windows looks for an app only when the kind of link has a key with this empty
; value. Windows brings the one for mailto. The key names no app and other apps
; may use it, so one that exists stays as it is, and it outlives this app.
Root: HKA; Subkey: "Software\Classes\mid"; ValueType: string; ValueName: ""; ValueData: "URL:mid"; Flags: createvalueifdoesntexist
Root: HKA; Subkey: "Software\Classes\mid"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""; Flags: createvalueifdoesntexist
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
; (src/autostart.rs). The box on the last page then stands for the window. An
; app that ran without Setup's administrator rights, or with rights that Setup
; can't tell, stays closed, as it would get Setup's.
[Run]
Filename: "{app}\flectar-mail.exe"; Parameters: "--in-tray"; Flags: nowait; Check: WasInTray and SameRights
Filename: "{app}\flectar-mail.exe"; Flags: nowait; Check: WasOpen and SameRights and WizardSilent
Filename: "{app}\flectar-mail.exe"; Description: "Open Flectar Mail"; Flags: nowait postinstall skipifsilent; Check: SameRights and not WasInTray
Filename: "{app}\flectar-mail.exe"; Description: "Open Flectar Mail"; Flags: nowait postinstall skipifsilent unchecked; Check: WasInTray or not SameRights

[Code]
// Setup and Uninstall end the running app before they touch its files. Windows'
// Restart Manager, which Setup uses by itself, can't do it for versions up to
// 0.1.0-beta.2 (#1722). They agree to end and don't, and as it closes their
// helper windows they go on without a tray icon and can't be opened again. It
// could only stop them by force, and a message being written would be lost. So
// this asks the app itself, which then saves what is open as it does on Quit.
// Restart Manager still finds the app and other programs that use its files,
// and shows them on the page before the installation.
// Handles and message parameters are 32 bits wide here, as Setup is a 32-bit
// program. A 64-bit Setup needs other types.
const
  // An app that quits gives waiting messages ten seconds to leave.
  END_LIMIT = 30000;
  ANSWER_LIMIT = 15000;
  MENU_LIMIT = 5000;
  MENU_TRIES = 5;
  MARK_LIMIT = 500;
  WM_NULL = $0000;
  WM_QUERYENDSESSION = $0011;
  WM_ENDSESSION = $0016;
  WM_CONTEXTMENU = $007B;
  WM_KEYDOWN = $0100;
  // The tray icon's message and number, as crates/i-slint-core has them.
  WM_TRAYICON = $8001;
  TRAY_ICON = 1;
  MN_GETHMENU = $01E1;
  MF_BYPOSITION = $0400;
  MF_HILITE = $0080;
  VK_RETURN = $0D;
  VK_ESCAPE = $1B;
  VK_UP = $26;
  ENDSESSION_CLOSEAPP = 1;
  SMTO_ABORTIFHUNG = 2;
  GWL_EXSTYLE = -20;
  WS_EX_TOOLWINDOW = $80;
  // The parent of windows that only take messages.
  HWND_MESSAGE = -3;
  PROCESS_TERMINATE = $0001;
  PROCESS_QUERY_LIMITED_INFORMATION = $1000;
  TOKEN_QUERY = $0008;
  TOKEN_ELEVATION = 20;
  FILE_SHARE_ALL = 7;
  OPEN_EXISTING = 3;

type
  TProcessIds = array[0..4095] of DWORD;

var
  Open, InTray, OtherRights: Boolean;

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
function OpenFile(Name: String; Access, Share, Security, Creation, Flags, Template: DWORD): Longint;
  external 'CreateFileW@kernel32.dll stdcall';
function GetFinalPathNameByHandle(FileHandle: Longint; Name: String; Size, Flags: DWORD): DWORD;
  external 'GetFinalPathNameByHandleW@kernel32.dll stdcall';
function OpenProcessToken(Process: THandle; Access: DWORD; var Token: THandle): BOOL;
  external 'OpenProcessToken@advapi32.dll stdcall';
function GetTokenInformation(Token: THandle; What: Integer; var Info: DWORD; Size: DWORD; var Needed: DWORD): BOOL;
  external 'GetTokenInformation@advapi32.dll stdcall';
function GetMenuItemCount(Menu: DWORD): Integer;
  external 'GetMenuItemCount@user32.dll stdcall';
function GetMenuState(Menu: DWORD; Item, Flags: UINT): Integer;
  external 'GetMenuState@user32.dll stdcall';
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

function SameRights: Boolean;
begin
  Result := not OtherRights;
end;

// Where the file really is, as its folder may have a short name or be reached
// through a link.
function RealPath(Name: String): String;
var
  FileHandle: Longint;
  Path: String;
  Size: DWORD;
begin
  Result := Name;
  FileHandle := OpenFile(Name, 0, FILE_SHARE_ALL, 0, OPEN_EXISTING, 0, 0);
  if FileHandle = -1 then
    Exit;
  Path := StringOfChar(#0, 1024);
  Size := GetFinalPathNameByHandle(FileHandle, Path, 1024, 0);
  if (Size > 0) and (Size < 1024) then
    Result := Copy(Path, 1, Size);
  CloseHandle(FileHandle);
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
  begin
    Name := Copy(Name, 1, Size);
    if CompareText(ExtractFileName(Name), 'flectar-mail.exe') = 0 then
      Result := CompareText(RealPath(Name), RealPath(ExpandConstant('{app}\flectar-mail.exe'))) = 0;
  end;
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

function LastIsMarked(Menu: DWORD): Boolean;
var
  State: Integer;
begin
  State := GetMenuState(Menu, GetMenuItemCount(Menu) - 1, MF_BYPOSITION);
  Result := (State <> -1) and ((State and MF_HILITE) <> 0);
end;

// Chooses the last entry of the open menu. The mouse may mark an entry too, so
// this looks which one is marked before it presses Enter. If it isn't the last
// one after a few tries, the menu closes with nothing chosen.
procedure ChooseLast(Window, Popup: HWND);
var
  Menu: DWORD;
  Tries, Waited: Integer;
begin
  Menu := 0;
  if SendMessageTimeout(Popup, MN_GETHMENU, 0, 0, SMTO_ABORTIFHUNG, MENU_LIMIT, Menu) = 0 then
    Menu := 0;
  if Menu <> 0 then
    for Tries := 0 to MENU_TRIES do
    begin
      if LastIsMarked(Menu) then
      begin
        PostMessage(Window, WM_KEYDOWN, VK_RETURN, 0);
        Exit;
      end;
      if Tries < MENU_TRIES then
        PostMessage(Window, WM_KEYDOWN, VK_UP, 0);
      Waited := 0;
      while (Waited < MARK_LIMIT) and not LastIsMarked(Menu) do
      begin
        Sleep(20);
        Waited := Waited + 20;
      end;
    end;
  Log('Closing the menu of Flectar Mail, as its last entry can not be marked.');
  PostMessage(Window, WM_KEYDOWN, VK_ESCAPE, 0);
end;

// Newer versions listen for an installer in a window of their own
// (src/closing.rs). Older ones only end from their tray menu, whose last entry
// is Quit in every language.
procedure AskToEnd(Process: DWORD);
var
  Window, Popup: HWND;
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
  // Another menu of the app would get the keys.
  Waited := 0;
  while (WindowOfClass(Process, '#32768') <> 0) and (Waited < MENU_LIMIT) do
  begin
    Sleep(50);
    Waited := Waited + 50;
  end;
  if WindowOfClass(Process, '#32768') <> 0 then
  begin
    Log('A menu of Flectar Mail is open.');
    Exit;
  end;
  PostMessage(Window, WM_TRAYICON, TRAY_ICON, WM_CONTEXTMENU);
  Waited := 0;
  Popup := 0;
  while (Popup = 0) and (Waited < MENU_LIMIT) do
  begin
    Sleep(50);
    Waited := Waited + 50;
    Popup := WindowOfClass(Process, '#32768');
  end;
  if Popup <> 0 then
    ChooseLast(Window, Popup);
end;

// 1 if the process has administrator rights, 0 if not, -1 if that can't be
// told.
function Elevation(Id: DWORD): Integer;
var
  Process, Token: THandle;
  Info, Needed: DWORD;
begin
  Result := -1;
  Process := OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, Id);
  if Process = 0 then
    Exit;
  if OpenProcessToken(Process, TOKEN_QUERY, Token) then
  begin
    Info := 0;
    if GetTokenInformation(Token, TOKEN_ELEVATION, Info, 4, Needed) then
      if Info = 0 then
        Result := 0
      else
        Result := 1;
    CloseHandle(Token);
  end;
  CloseHandle(Process);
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
  Ids, Asked: TArrayOfInteger;
  I, J, Waited, Rights: Integer;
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
      Rights := Elevation(Ids[I]);
      if (Rights = -1) or (Rights <> Elevation(GetCurrentProcessId)) then
      begin
        OtherRights := True;
        Log('Flectar Mail runs with other rights than Setup, which does not start it again.');
      end;
      SetArrayLength(Asked, GetArrayLength(Asked) + 1);
      Asked[GetArrayLength(Asked) - 1] := Ids[I];
      AskToEnd(Ids[I]);
    end;
  end;
  Waited := 0;
  while Running and (Waited < END_LIMIT) do
  begin
    // An agent's app may start its connection again at once. What was asked to
    // end is left to finish, also when its windows are gone.
    Ids := OurProcesses;
    for I := 0 to GetArrayLength(Ids) - 1 do
    begin
      Any := False;
      for J := 0 to GetArrayLength(Asked) - 1 do
        if Asked[J] = Ids[I] then
          Any := True;
      if not Any then
        LookAtWindows(Ids[I], Any, Visible);
      if not Any then
        Stop(Ids[I]);
    end;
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
// it was, if the app doesn't end. That is also so with
// /FORCECLOSEAPPLICATIONS, as force could lose a message being written.
// Inno has /CLOSEAPPLICATIONS win over /NOCLOSEAPPLICATIONS, and the same with
// restarting. Here the option that prevents wins.
function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if WizardSilent and Running then
    if Told('/NOCLOSEAPPLICATIONS') or not EndTheApp then
      Result := 'Flectar Mail is still running. Quit it and run Setup again.';
end;

// Setup's window doesn't react while it waits, so the page says why.
function EndTheAppFromThePage: Boolean;
var
  Before: String;
begin
  Before := WizardForm.PageDescriptionLabel.Caption;
  WizardForm.PageDescriptionLabel.Caption := SetupMessage(msgStatusClosingApplications);
  WizardForm.NextButton.Enabled := False;
  WizardForm.Refresh;
  Result := EndTheApp;
  WizardForm.NextButton.Enabled := True;
  WizardForm.PageDescriptionLabel.Caption := Before;
end;

function AsksToCloseIt: Boolean;
begin
  Result := MsgBox(RunningMessage(msgSetupAppRunningError), mbError, MB_OKCANCEL) = IDOK;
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
      Ended := EndTheAppFromThePage;
    if not Ended then
    begin
      if not AsksToCloseIt then
      begin
        Result := False;
        Exit;
      end;
      Ended := not Running;
    end;
  end;
end;

// One last look before the first file. That page doesn't come if Restart
// Manager can't close the app, as when it runs with administrator rights, and
// the app may have been started again since.
procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssInstall) and not WizardSilent then
    while Running do
      if not AsksToCloseIt then
        Abort;
end;

type
  // Declared up to the one method that is called here.
  ICustomDestinationList = interface(IUnknown)
    '{6332DEBF-87B5-4670-90C0-5E57B408A49E}'
    procedure SetAppID;
    procedure BeginList;
    procedure AppendCategory;
    procedure AppendKnownCategory;
    procedure AddUserTasks;
    procedure CommitList;
    procedure GetRemovedDestinations;
    function DeleteList(AppID: String): HResult;
  end;

// The app offers a new email in the menu of its taskbar button
// (src/jump_list.rs), which Windows keeps and has uninstallers remove
// (https://learn.microsoft.com/windows/win32/api/shobjidl_core/nf-shobjidl_core-icustomdestinationlist-deletelist).
procedure RemoveJumpList;
var
  List: ICustomDestinationList;
begin
  try
    List := ICustomDestinationList(CreateComObject(StringToGuid('{77F10CF0-3DB5-4966-B520-B7C54FD35ED6}')));
    List.DeleteList('Flectar.FlectarMail');
  except
    Log('The jump list stays: ' + GetExceptionMessage);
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
    RemoveJumpList;
  end;
end;

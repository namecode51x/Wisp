; <path-to-Inno>/ISCC.exe resources/installer/wisp-setup.iss
; Builds the Wisp installer from out/wisp-x64/*.exe build artifacts.

#define MyAppName "Wisp"
#define MyAppVersion "3.10.0"
#define MyAppPublisher "Wisp Contributors"
#define MyAppURL "https://github.com/glzr-io/glazewm"
#define MyAppExeName "wisp.exe"

[Setup]
AppId={{4F4646B8-BD5F-4C55-B2E7-9822927F4515}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppUpdatesURL={#MyAppURL}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName=Wisp
SetupIconFile=..\assets\icon.ico
UninstallDisplayName=Wisp
UninstallDisplayIcon={app}\wisp.exe
; Stable output location.
OutputDir=..\..\out
OutputBaseFilename=wisp-{#MyAppVersion}-setup-x64
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
PrivilegesRequired=admin
MinVersion=10.0
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
LicenseFile=..\..\LICENSE.md
VersionInfoVersion={#MyAppVersion}
VersionInfoTextVersion={#MyAppVersion}

[Languages]
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Messages]
spanish.WelcomeLabel2=Este asistente instalará [name/ver] en tu equipo.%n%nUn gestor de ventanas en mosaico para Windows, inspirado en i3wm.%n%nSe recomienda cerrar todas las demás aplicaciones antes de continuar.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "autostart"; Description: "Iniciar Wisp automáticamente al encender Windows"; GroupDescription: "Arranque automático"
Name: "autoupdate"; Description: "Buscar actualizaciones nuevas automáticamente (semanalmente)"; GroupDescription: "Actualizaciones automáticas"

[Files]
Source: "..\..\out\wisp-x64\wisp.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\out\wisp-x64\wisp-watcher.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\out\wisp-x64\wisp-cli.exe"; DestDir: "{app}\cli"; Flags: ignoreversion
Source: "wisp-update.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "version.txt"; DestDir: "{app}"; Flags: ignoreversion

[Registry]
; Remove the app's own startup entry when the app is uninstalled.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; \
  ValueType: string; ValueName: "Wisp"; Flags: uninsdeletevalue dontcreatekey

[Icons]
Name: "{group}\Wisp"; Filename: "{app}\wisp.exe"
Name: "{group}\Buscar actualizaciones"; Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File ""{app}\wisp-update.ps1"""
Name: "{group}\{cm:UninstallProgram,Wisp}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\Wisp"; Filename: "{app}\wisp.exe"; Tasks: desktopicon

[Run]
; Enable OS logon startup through the app's own logic (registers a `--boot`
; delayed/low-impact start), keeping naming consistent with the tray option.
Filename: "{app}\wisp.exe"; Parameters: "startup enable"; \
  Flags: runhidden skipifsilent; Tasks: autostart
Filename: "{app}\wisp.exe"; Parameters: "startup enable"; \
  Flags: runhidden; Tasks: autostart; Check: IsSilent

; Register the weekly auto-update scheduled task with highest privileges,
; required for the silent per-machine install of newer official versions.
Filename: "{sys}\schtasks.exe"; \
  Parameters: "/Create /F /RL HIGHEST /TN ""Wisp Auto-Update"" /SC WEEKLY /D SUN /ST 12:00 /TR ""\""{sys}\WindowsPowerShell\v1.0\powershell.exe\"" -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \""{app}\wisp-update.ps1\"""""; \
  Flags: runhidden; Tasks: autoupdate

; Optionally launch Wisp right after setup finishes.
Filename: "{app}\wisp.exe"; Description: "Iniciar Wisp ahora"; \
  Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{sys}\schtasks.exe"; Parameters: "/Delete /F /TN ""Wisp Auto-Update"""; Flags: runhidden

[Code]
// Whether this install is running in silent mode. Used to run the startup
// command in both interactive and silent installs (see the `autostart` task).
function IsSilent(): Boolean;
begin
  Result := WizardSilent();
end;
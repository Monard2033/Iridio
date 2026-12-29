; Iridio Installer (Inno Setup 6.7+)
; Compiles target\release\Iridio.exe + assets\ (fonts, icons, 3D assets) into dist\Iridio-<version>-Setup.exe

#ifndef AppVersion
  #define AppVersion "0.8.8"
#endif

#define MyAppName "Iridio"
#define MyAppPublisher "Iridio"
#define MyAppURL "https://github.com/Monard2033/Iridio"
#define MyAppExeName "Iridio.exe"

[Setup]
AppId={{7B6F4C28-3D7C-4A42-9F83-2A1E9C0C2026}
AppName={#MyAppName}
AppVersion={#AppVersion}
AppVerName={#MyAppName} {#AppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
; Program Files installation satisfies Windows uiAccess="true" path security when code-signed
DefaultDirName={autopf}\{#MyAppName}
; Same AppId as the app's previous name, but always install into the new folder
UsePreviousAppDir=no
DefaultGroupName={#MyAppName}
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=dialog commandline
LicenseFile=..\LICENSE
SetupIconFile=..\assets\app_icon.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
OutputDir=..\dist
OutputBaseFilename=Iridio-{#AppVersion}-Setup
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern dynamic
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=force
CloseApplicationsFilter={#MyAppExeName}
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "autostart"; Description: "Launch {#MyAppName} automatically when Windows starts"; GroupDescription: "Startup:"

[Files]
Source: "..\target\release\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
; Bundle all fonts (Geist, Inter, Manrope, NotoSans, Nunito, Roboto), icons, and future 3D assets
Source: "..\assets\*"; DestDir: "{app}\assets"; Flags: ignoreversion recursesubdirs createallsubdirs; Excludes: "*.rc,*.manifest"
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\PRIVACY.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\SECURITY.md"; DestDir: "{app}"; Flags: ignoreversion

; Legacy: the install made under the app's previous name (same AppId)
#define OldAppName "Win11Notch"
[InstallDelete]
Type: filesandordirs; Name: "{autopf}\{#OldAppName}"
Type: filesandordirs; Name: "{autoprograms}\{#OldAppName}"
Type: files; Name: "{autodesktop}\{#OldAppName}.lnk"

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{group}\{#MyAppName} Settings"; Filename: "{app}\{#MyAppExeName}"; Parameters: "--settings"
Name: "{group}\{cm:UninstallProgram,{#MyAppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "schtasks.exe"; Parameters: "/Delete /TN ""Iridio"" /F"; Flags: runhidden; RunOnceId: "RemoveStartupTask"
Filename: "{app}\{#MyAppExeName}"; Parameters: "--quit"; Flags: runhidden waituntilterminated; RunOnceId: "QuitIridio"
Filename: "{cmd}"; Parameters: "/C taskkill /F /IM {#MyAppExeName} >NUL 2>&1"; Flags: runhidden; RunOnceId: "StopIridio"

[Code]
function InitializeSetup(): Boolean;
var
  ResultCode: Integer;
begin
  // Signal any running Iridio instance via --quit first so it restores the native Windows taskbar cleanly.
  ExtractTemporaryFile('{#MyAppExeName}');
  Exec(ExpandConstant('{tmp}\{#MyAppExeName}'), '--quit', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec('taskkill.exe', '/F /IM {#MyAppExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  // A copy still running under the previous name
  Exec('taskkill.exe', '/F /IM {#OldAppName}.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := True;
end;

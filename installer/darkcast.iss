#define MyAppName "Darkcast"
#define MyAppVersion "1.4.1"
#define MyAppPublisher "VinceV52"
#define MyAppURL "https://github.com/VinceV52/darkcast-win"
#define MyAppExeName "Darkcast.exe"

[Setup]
; Unique AppId so Windows tracks upgrades/uninstalls cleanly
AppId={{8E3C9F1A-4B2D-4F7A-9C1E-5D8A3B6E2F90}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}
AppUpdatesURL={#MyAppURL}

; Per-user install (no Admin / UAC prompt)
PrivilegesRequired=lowest
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes

; License & Output
LicenseFile=..\LICENSE
OutputDir=Output
OutputBaseFilename=Darkcast-Setup-v{#MyAppVersion}
; SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\{#MyAppExeName}

; Compression & Upgrade Safety
Compression=lzma2/ultra64
SolidCompression=yes
CloseApplications=yes
RestartApplications=no

; Native Obsidian & Crimson Dark Theme (Inno Setup 6.7+, zero external skin DLLs)
WizardStyle=modern dark includetitlebar hidebevels
WizardBackColor=#0A0A0D
WizardImageBackColor=#0A0A0D
WizardSmallImageBackColor=#0A0A0D
WizardImageFile=assets\wizard_sidebar.png
WizardSmallImageFile=assets\wizard_header.png
WizardImageStretch=yes
DisableWelcomePage=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Messages]
WelcomeLabel2=This will install [name/ver] on your computer.%n%nDarkcast is a fast, native Rust launcher designed to stay out of your way:%n  • Ultra-low memory footprint%n  • 100% local — zero telemetry, no accounts, no tracking%n  • Modular tools that stay off until you need them%n%nClick Next to continue, or Cancel to exit Setup.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "startup"; Description: "Launch {#MyAppName} automatically when Windows starts"; GroupDescription: "Startup:"

[Files]
Source: "..\target\release\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Registry]
; Clean HKCU startup entry (automatically removed on uninstall)
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "{#MyAppName}"; ValueData: """{app}\{#MyAppExeName}"""; Flags: uninsdeletevalue; Tasks: startup

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent
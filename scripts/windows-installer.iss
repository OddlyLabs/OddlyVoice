; OddlyVoice Windows User Installer (Inno Setup 6)
; Invoked via scripts/build-single-exe.ps1 -BuildInstaller

#ifndef AppVersion
  #define AppVersion "0.1.9"
#endif
#ifndef AppNumericVersion
  #define AppNumericVersion "0.1.9.0"
#endif
#ifndef AppExePath
  #define AppExePath "..\dist\OddlyVoice-0.1.9-win-x64.exe"
#endif
#ifndef AppIconPath
  #define AppIconPath "..\assets\icons\app.ico"
#endif
#ifndef OutputDir
  #define OutputDir "..\dist"
#endif
#ifndef OutputBaseFilename
  #define OutputBaseFilename "OddlyVoice-0.1.9-win-x64-setup"
#endif
#ifndef ArchAllowed
  #define ArchAllowed "x64"
#endif
#ifndef ArchInstall64
  #define ArchInstall64 "x64"
#endif

[Setup]
AppId={{8E2D7F4B-5C3A-4B9E-9A1D-2F6C8E4A7B10}
AppName=OddlyVoice
AppVersion={#AppVersion}
AppVerName=OddlyVoice {#AppVersion}
AppPublisher=OddlyLabs
AppPublisherURL=https://github.com/OddlyLabs/OddlyVoice
AppSupportURL=https://github.com/OddlyLabs/OddlyVoice/issues
AppUpdatesURL=https://github.com/OddlyLabs/OddlyVoice/releases
DefaultDirName={localappdata}\Programs\OddlyVoice
DefaultGroupName=OddlyVoice
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed={#ArchAllowed}
ArchitecturesInstallIn64BitMode={#ArchInstall64}
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
SetupIconFile={#AppIconPath}
UninstallDisplayIcon={app}\OddlyVoice.exe
UninstallDisplayName=OddlyVoice
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
AppMutex=Local\OddlyVoiceSingleInstanceMutex
CloseApplications=yes
RestartApplications=no
VersionInfoVersion={#AppNumericVersion}
VersionInfoCompany=OddlyLabs
VersionInfoDescription=OddlyVoice Setup
VersionInfoProductName=OddlyVoice
VersionInfoProductVersion={#AppVersion}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Shortcuts:"
Name: "startmenuicon"; Description: "Add to &Start Menu (searchable via Windows Start)"; GroupDescription: "Shortcuts:"
Name: "autostart"; Description: "Launch OddlyVoice at Windows startup (hidden in system tray)"; GroupDescription: "Startup:"

[Files]
Source: "{#AppExePath}"; DestDir: "{app}"; DestName: "OddlyVoice.exe"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\OddlyVoice"; Filename: "{app}\OddlyVoice.exe"; Comment: "OddlyVoice - Voice Input"; AppUserModelID: "OddlyLabs.OddlyVoice"; Tasks: startmenuicon
Name: "{autodesktop}\OddlyVoice"; Filename: "{app}\OddlyVoice.exe"; Comment: "OddlyVoice - Voice Input"; AppUserModelID: "OddlyLabs.OddlyVoice"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "OddlyVoice"; ValueData: """{app}\OddlyVoice.exe"" --autostart"; Flags: uninsdeletevalue; Tasks: autostart
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "OddlyVoice"; Flags: uninsdeletevalue dontcreatekey

[Run]
Filename: "{app}\OddlyVoice.exe"; Description: "Launch OddlyVoice"; Flags: nowait postinstall skipifsilent
Filename: "{win}\explorer.exe"; Parameters: "/select,""{autoprograms}\OddlyVoice.lnk"""; Description: "Open Start Menu shortcut location to pin OddlyVoice to Start (right-click -> Pin to Start)"; Flags: nowait postinstall unchecked skipifsilent; Tasks: startmenuicon

[UninstallDelete]
Type: files; Name: "{app}\OddlyVoice.exe.old"
Type: files; Name: "{app}\OddlyVoice.exe.new"
Type: files; Name: "{autodesktop}\OddlyVoice.lnk"
Type: files; Name: "{autoprograms}\OddlyVoice.lnk"

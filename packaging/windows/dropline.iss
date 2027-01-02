#ifndef AppVersion
  #define AppVersion "0.1.25"
#endif
#ifndef SourceDir
  #define SourceDir "..\..\dist\windows\dropline"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\dist\windows"
#endif

[Setup]
AppId={{7A3C9E41-5B2D-4F86-A104-9E2C6D8B3F12}
AppName=Dropline
AppVersion={#AppVersion}
AppPublisher=novakr12
AppPublisherURL=https://github.com/novakr12/dropline
DefaultDirName={autopf}\Dropline
DefaultGroupName=Dropline
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
AppMutex=DroplineAppMutex
CloseApplications=force
SetupIconFile=..\..\assets\dropline.ico
UninstallDisplayIcon={app}\dropline.exe
OutputDir={#OutputDir}
OutputBaseFilename=dropline-{#AppVersion}-x86_64-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked
Name: "startup"; Description: "Start Dropline in the background when signing in"; Flags: checkedonce

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\Dropline"; Filename: "{app}\dropline.exe"; AppUserModelID: "io.github.novakr12.Dropline"
Name: "{autodesktop}\Dropline"; Filename: "{app}\dropline.exe"; Tasks: desktopicon; AppUserModelID: "io.github.novakr12.Dropline"
Name: "{userstartup}\Dropline"; Filename: "{app}\dropline.exe"; Parameters: "--daemon"; Tasks: startup; AppUserModelID: "io.github.novakr12.Dropline"

[Run]
Filename: "{app}\dropline.exe"; Description: "Launch Dropline"; Flags: nowait postinstall skipifsilent

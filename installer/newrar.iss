[Setup]
AppName=NewRAR
AppVersion=0.2.0
DefaultDirName={localappdata}\NewRAR
DefaultGroupName=NewRAR
PrivilegesRequired=lowest
OutputDir=..\dist
OutputBaseFilename=NewRAR-InnoSetup-0.2.0
Compression=lzma2/ultra64
SolidCompression=yes
ArchitecturesInstallIn64BitMode=x64compatible
SetupIconFile=..\assets\newrar.ico
UninstallDisplayIcon={app}\newrar.exe

[Files]
Source: "..\target\release\newrar.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\NewRAR"; Filename: "{app}\newrar.exe"
Name: "{userdesktop}\NewRAR"; Filename: "{app}\newrar.exe"

[Run]
Filename: "{app}\newrar.exe"; Parameters: "--install-menu"; Flags: runhidden nowait
Filename: "{app}\newrar.exe"; Description: "启动 NewRAR"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{app}\newrar.exe"; Parameters: "--uninstall-menu"; Flags: runhidden

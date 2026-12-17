[Setup]
AppName=ZPack
AppVersion=0.2.0
DefaultDirName={localappdata}\ZPack
DefaultGroupName=ZPack
PrivilegesRequired=lowest
OutputDir=..\dist
OutputBaseFilename=ZPack-InnoSetup-0.2.0
Compression=lzma2/ultra64
SolidCompression=yes
ArchitecturesInstallIn64BitMode=x64compatible
SetupIconFile=..\assets\zpack.ico
UninstallDisplayIcon={app}\zpack.exe

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "japanese"; MessagesFile: "compiler:Languages\Japanese.isl"

[Files]
Source: "..\target\release\zpack.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\ZPack"; Filename: "{app}\zpack.exe"
Name: "{userdesktop}\ZPack"; Filename: "{app}\zpack.exe"

[Run]
Filename: "{app}\zpack.exe"; Parameters: "--install-menu"; Flags: runhidden nowait
Filename: "{app}\zpack.exe"; Description: "Launch ZPack"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{app}\zpack.exe"; Parameters: "--uninstall-menu"; Flags: runhidden

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef Version4
  #define Version4 "0.0.0.0"
#endif
#ifndef StageDir
  #define StageDir "..\..\dist\windows-stage"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif
#ifndef OutputBaseFilename
  #define OutputBaseFilename "pi-coding-agent-desktop-windows-x64-setup"
#endif
#ifndef IconFile
  #define IconFile "..\..\assets\icons\app\pi-coding-agent-desktop.ico"
#endif

[Setup]
AppId={{5F0F8D5E-2C27-4E8E-8A0F-6D3B1F7C9A42}
AppName=Pi Coding Agent Desktop
AppVersion={#AppVersion}
AppVerName=Pi Coding Agent Desktop {#AppVersion}
AppPublisher=a2559fb
AppPublisherURL=https://github.com/a2559fb/pi-desktop
AppSupportURL=https://github.com/a2559fb/pi-desktop
DefaultDirName={localappdata}\Programs\Pi Coding Agent Desktop
DefaultGroupName=Pi Coding Agent Desktop
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
SetupIconFile={#IconFile}
UninstallDisplayIcon={app}\pi-coding-agent-desktop.exe
VersionInfoVersion={#Version4}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#StageDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{group}\Pi Coding Agent Desktop"; Filename: "{app}\pi-coding-agent-desktop.exe"; IconFilename: "{app}\pi-coding-agent-desktop.exe"
Name: "{userdesktop}\Pi Coding Agent Desktop"; Filename: "{app}\pi-coding-agent-desktop.exe"; IconFilename: "{app}\pi-coding-agent-desktop.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\pi-coding-agent-desktop.exe"; Description: "{cm:LaunchProgram,Pi Coding Agent Desktop}"; Flags: nowait postinstall skipifsilent

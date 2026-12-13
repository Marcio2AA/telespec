; Instalador do TeleSpec (Inno Setup 6). Instala só para o usuário: não pede administrador.
#define AppVer GetEnv("TS_VERSION")

[Setup]
AppId={{3C7E1B52-9A4D-4F0B-8E26-71D5A0C4B9E3}
AppName=TeleSpec
AppVersion={#AppVer}
AppVerName=TeleSpec {#AppVer}
AppPublisher=TeleSpec
DefaultDirName={localappdata}\Programs\TeleSpec
DefaultGroupName=TeleSpec
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputDir=..\..\build
OutputBaseFilename=TeleSpec-{#AppVer}-windows-x64-instalador
SetupIconFile=telespec.ico
UninstallDisplayIcon={app}\TeleSpec.exe
UninstallDisplayName=TeleSpec
Compression=lzma2/max
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
WizardStyle=modern
CloseApplications=yes

[Languages]
Name: "ptbr"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "..\..\build\dist\TeleSpec\*"; DestDir: "{app}"; Flags: recursesubdirs createallsubdirs ignoreversion

[Icons]
Name: "{autoprograms}\TeleSpec"; Filename: "{app}\TeleSpec.exe"
Name: "{autodesktop}\TeleSpec"; Filename: "{app}\TeleSpec.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\TeleSpec.exe"; Description: "{cm:LaunchProgram,TeleSpec}"; Flags: nowait postinstall skipifsilent

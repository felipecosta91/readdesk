; Compilar com: iscc /DVersion=0.1.0 packaging\windows\redesk.iss
#ifndef Version
  #define Version "0.0.0"
#endif

[Setup]
AppId={{6B1C7E52-3C0B-4E0E-9A55-1D8B7B0F4A21}
AppName=Redesk
AppVersion={#Version}
AppPublisher=Redesk
DefaultDirName={autopf}\Redesk
DisableProgramGroupPage=yes
DisableDirPage=yes
LicenseFile=..\..\LICENSE
OutputDir=..\..\dist
OutputBaseFilename=Redesk-{#Version}-windows-x64-instalador
SetupIconFile=..\..\assets\icon.ico
UninstallDisplayIcon={app}\redesk.exe
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Necessário para liberar a porta no firewall.
PrivilegesRequired=admin
CloseApplications=force
WizardStyle=modern

[Languages]
Name: "pt"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"

[Files]
Source: "..\..\target\release\redesk.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Redesk"; Filename: "{app}\redesk.exe"
Name: "{autodesktop}\Redesk"; Filename: "{app}\redesk.exe"

[Run]
; Só aceita conexões vindas da mesma rede local.
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Redesk"""; Flags: runhidden
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""Redesk"" dir=in action=allow program=""{app}\redesk.exe"" remoteip=localsubnet profile=any enable=yes"; StatusMsg: "Liberando o Redesk no firewall..."; Flags: runhidden
Filename: "{app}\redesk.exe"; Description: "Abrir o Redesk agora"; Flags: postinstall nowait runasoriginaluser

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM redesk.exe"; Flags: runhidden; RunOnceId: "Close"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Redesk"""; Flags: runhidden; RunOnceId: "Firewall"

[Registry]
; O início automático é ligado pelo próprio aplicativo; aqui só é limpo na remoção.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "Redesk"; Flags: dontcreatekey uninsdeletevalue

; Instalador do Windows (crab-windows-x86_64-setup.exe), no molde do Spider.
; Gerado por scripts/package-windows.ps1:
;   iscc /DAppVersion=0.4.0 packaging\windows\crab.iss
;
; Instala por usuário, sem administrador (a primeira tela oferece "para todos os usuários").
; Deixa o Crab pronto: atalho no menu Iniciar, início com o Windows, regra no firewall (o único
; passo que pede administrador) e, no fim, abre o Crab para parear com o Fedora.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\..\target\release"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif

[Setup]
; Nunca mude o AppId: é por ele que o Windows acha a cópia instalada (atualizar, desinstalar).
AppId={{15CC3E51-83A5-403B-B8AC-59EFEA2A8EF3}
AppName=Crab
AppVersion={#AppVersion}
AppVerName=Crab {#AppVersion}
AppPublisher=Herlon D. Filgueira
AppPublisherURL=https://github.com/herlondf/crab
AppSupportURL=https://github.com/herlondf/crab/issues
AppUpdatesURL=https://github.com/herlondf/crab/releases
AppComments=Um teclado e um mouse para dois computadores, pela rede
DefaultDirName={autopf}\Crab
DefaultGroupName=Crab
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename=crab-windows-x86_64-setup
SetupIconFile=..\..\assets\crab.ico
; O caranguejo no assistente (100% e 200% de escala; gerado por scripts/icons.sh).
WizardImageFile=wizard-100.bmp,wizard-200.bmp
WizardSmallImageFile=wizard-small-100.bmp,wizard-small-200.bmp
; Usa o idioma do Windows sem perguntar.
ShowLanguageDialog=no
UninstallDisplayIcon={app}\crab.ico
UninstallDisplayName=Crab
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=no
ChangesEnvironment=yes

[Languages]
Name: "brazilianportuguese"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "autostart"; Description: "Iniciar o Crab com o Windows"; GroupDescription: "Configuração:"
Name: "firewall"; Description: "Liberar o Crab no firewall do Windows (pede permissão de administrador; sem isso o Fedora não conecta)"; GroupDescription: "Configuração:"
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "addtopath"; Description: "Pôr o comando crab no PATH"; GroupDescription: "Linha de comando:"; Flags: unchecked

[Files]
Source: "{#SourceDir}\crab.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\assets\crab.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
; Pelo conhost --headless: abre a janela do Crab sem piscar um console.
Name: "{autoprograms}\Crab"; Filename: "{sys}\conhost.exe"; Parameters: "--headless ""{app}\crab.exe"" open"; WorkingDir: "{app}"; IconFilename: "{app}\crab.ico"; Comment: "Use o teclado e o mouse deste Windows no Fedora"
Name: "{autodesktop}\Crab"; Filename: "{sys}\conhost.exe"; Parameters: "--headless ""{app}\crab.exe"" open"; WorkingDir: "{app}"; IconFilename: "{app}\crab.ico"; Tasks: desktopicon

[Registry]
; Início com o login, sem janela (o mesmo valor que o `crab install` e a janela usam).
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Crab"; \
  ValueData: """{sys}\conhost.exe"" --headless ""{app}\crab.exe"" server --background"; Tasks: autostart; Flags: uninsdeletevalue
; Marca que a regra do firewall foi criada, para a desinstalação removê-la.
Root: HKCU; Subkey: "Software\Crab"; ValueType: dword; ValueName: "FirewallRule"; ValueData: 1; Tasks: firewall; Flags: uninsdeletekey
; O PATH do usuário (ou o da máquina, instalando para todos).
Root: HKA; Subkey: "{code:EnvKey}"; ValueType: expandsz; ValueName: "Path"; \
  ValueData: "{olddata};{app}"; Tasks: addtopath; Check: NeedsAddPath(ExpandConstant('{app}'))

[Run]
; Regra do firewall: um UAC só, para apagar a antiga e criar a nova. Vale em qualquer perfil de
; rede (muita rede de casa fica como "Pública"); a conexão já exige TLS e pareamento.
Filename: "{sys}\cmd.exe"; \
  Parameters: "/c netsh advfirewall firewall delete rule name=Crab >nul 2>&1 & netsh advfirewall firewall add rule name=Crab dir=in action=allow enable=yes profile=any ""program={app}\crab.exe"""; \
  Verb: "runas"; Flags: shellexec runhidden waituntilterminated; Tasks: firewall; \
  Check: NeedsFirewallRule; StatusMsg: "Liberando o Crab no firewall..."
Filename: "{sys}\conhost.exe"; Parameters: "--headless ""{app}\crab.exe"" open"; \
  Description: "Abrir o Crab agora (para parear com o Fedora)"; Flags: nowait postinstall skipifsilent
; Instalação silenciosa (atualização pelo Crab): sobe o servidor de novo e, com /RELAUNCH=1,
; abre a janela (crab open também sobe o servidor).
Filename: "{sys}\conhost.exe"; Parameters: "--headless ""{app}\crab.exe"" server --background"; \
  Flags: nowait runhidden; Check: WizardSilent and not Relaunch
Filename: "{sys}\conhost.exe"; Parameters: "--headless ""{app}\crab.exe"" open"; \
  Flags: nowait runhidden; Check: Relaunch

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM crab.exe"; Flags: runhidden; RunOnceId: "ParaOCrab"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=Crab"; \
  Verb: "runas"; Flags: shellexec runhidden waituntilterminated; Check: HasFirewallRule; RunOnceId: "TiraDoFirewall"

[Code]
// Fecha o Crab antes de trocar o crab.exe (atualização): o servidor fica rodando em segundo
// plano e seguraria o arquivo.
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM crab.exe', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Result := '';
end;

// A regra já existe (atualização)? Consultar não pede administrador; só cria se faltar, para
// não mostrar o aviso do UAC a cada versão nova.
function NeedsFirewallRule: Boolean;
var
  Code: Integer;
begin
  Result := not (Exec(ExpandConstant('{sys}\netsh.exe'), 'advfirewall firewall show rule name=Crab',
    '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 0));
end;

function Relaunch: Boolean;
begin
  Result := WizardSilent and (ExpandConstant('{param:RELAUNCH|0}') = '1');
end;

function HasFirewallRule: Boolean;
var
  V: Cardinal;
begin
  Result := RegQueryDWordValue(HKEY_CURRENT_USER, 'Software\Crab', 'FirewallRule', V) and (V = 1);
end;

function EnvKey(Param: String): String;
begin
  if IsAdminInstallMode then
    Result := 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment'
  else
    Result := 'Environment';
end;

function NeedsAddPath(Dir: String): Boolean;
var
  Path: String;
  Root: Integer;
begin
  if IsAdminInstallMode then Root := HKEY_LOCAL_MACHINE else Root := HKEY_CURRENT_USER;
  if not RegQueryStringValue(Root, EnvKey(''), 'Path', Path) then
  begin
    Result := True;
    exit;
  end;
  Result := Pos(';' + Uppercase(Dir) + ';', ';' + Uppercase(Path) + ';') = 0;
end;

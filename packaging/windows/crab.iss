; Instalador do Windows (crab-windows-x86_64-setup.exe), no molde do Spider.
; Gerado por scripts/package-windows.ps1:
;   iscc /DAppVersion=0.4.0 packaging\windows\crab.iss
;
; Instala por usuário, sem administrador (a primeira tela oferece "para todos os usuários").
; Para todos os usuários: configuração, certificado e pareamentos ficam em %ProgramData%\Crab
; (os mesmos em qualquer conta) e a tarefa de início sobe o Crab em toda conta que entrar.
; Deixa o Crab pronto: atalho no menu Iniciar, início com o Windows, regra no firewall (o único
; passo que pede administrador) e, no fim, abre o Crab.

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
AppComments=Um teclado e um mouse para vários computadores, pela rede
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
Name: "system"; Description: "Preparar o Windows para o Crab: firewall e privilégios de administrador (recomendado; pede permissão uma vez). Sem isso os outros computadores não conectam e programas abertos como administrador, como o Delphi, ficam sem teclado e mouse compartilhados"; GroupDescription: "Configuração:"
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "addtopath"; Description: "Pôr o comando crab no PATH"; GroupDescription: "Linha de comando:"; Flags: unchecked

[Dirs]
; A pasta comum, com escrita para todas as contas (qualquer uma pode mudar a configuração).
Name: "{commonappdata}\Crab"; Permissions: users-modify; Check: IsAdminInstallMode

[Files]
Source: "{#SourceDir}\crab.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\assets\crab.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
; Pelo conhost --headless: abre a janela do Crab sem piscar um console.
Name: "{autoprograms}\Crab"; Filename: "{sys}\conhost.exe"; Parameters: "--headless ""{app}\crab.exe"" open"; WorkingDir: "{app}"; IconFilename: "{app}\crab.ico"; Comment: "Um teclado e um mouse para vários computadores"
Name: "{autodesktop}\Crab"; Filename: "{sys}\conhost.exe"; Parameters: "--headless ""{app}\crab.exe"" open"; WorkingDir: "{app}"; IconFilename: "{app}\crab.ico"; Tasks: desktopicon

[Registry]
; Sem a preparação do sistema, o início é pela chave Run (sem privilégios). Com ela, quem sobe o
; Crab é a tarefa agendada elevada que o `crab setup-admin` cria. `start` sobe no papel gravado
; (servidor ou cliente, `crab papel`).
Root: HKA; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Crab"; \
  ValueData: """{sys}\conhost.exe"" --headless ""{app}\crab.exe"" start"; Tasks: autostart and not system; Flags: uninsdeletevalue
; Marca que a preparação do sistema foi feita, para a desinstalação desfazê-la.
Root: HKA; Subkey: "Software\Crab"; ValueType: dword; ValueName: "SystemSetup"; ValueData: 1; Tasks: system; Flags: uninsdeletekey
; A tarefa já é a de todas as contas (as versões antigas criavam só para quem instalou).
; 2: a tarefa também deixa contas sem administrador rodá-la (v0.12.1).
Root: HKA; Subkey: "Software\Crab"; ValueType: dword; ValueName: "AllUsersTask"; ValueData: 2; Tasks: system; Check: IsAdminInstallMode
; O PATH do usuário (ou o da máquina, instalando para todos).
Root: HKA; Subkey: "{code:EnvKey}"; ValueType: expandsz; ValueName: "Path"; \
  ValueData: "{olddata};{app}"; Tasks: addtopath; Check: NeedsAddPath(ExpandConstant('{app}'))

[Run]
; Um UAC só: tarefa de início elevado (o Crab vê o teclado mesmo com programas abertos como
; administrador) e firewall (apaga também os bloqueios que o Windows cria sozinho).
Filename: "{app}\crab.exe"; \
  Parameters: "setup-admin install --exe ""{app}\crab.exe"" {code:DisabledFlag} {code:AllUsersFlag}"; \
  Verb: "runas"; Flags: shellexec runhidden waituntilterminated; Tasks: system; \
  Check: NeedsSystemSetup; StatusMsg: "Preparando o Windows para o Crab..."
Filename: "{sys}\conhost.exe"; Parameters: "--headless ""{app}\crab.exe"" open"; \
  Description: "Iniciar o Crab agora"; Flags: nowait postinstall skipifsilent
; Instalação silenciosa (atualização pelo Crab): sobe o servidor de novo (pela tarefa elevada,
; se houver) e, com /RELAUNCH=1, abre a janela.
Filename: "{app}\crab.exe"; Parameters: "start"; Flags: nowait runhidden; Check: WizardSilent and not Relaunch
Filename: "{sys}\conhost.exe"; Parameters: "--headless ""{app}\crab.exe"" open"; \
  Flags: nowait runhidden; Check: Relaunch

[UninstallDelete]
; Para todos os usuários: a configuração comum sai junto (sem ela, uma instalação "só para mim"
; depois não acharia a pasta comum velha).
Type: filesandordirs; Name: "{commonappdata}\Crab"; Check: IsAdminInstallMode

[UninstallRun]
Filename: "{app}\crab.exe"; Parameters: "stop"; Flags: runhidden waituntilterminated; RunOnceId: "PedeParaSair"
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM crab.exe"; Flags: runhidden; RunOnceId: "ParaOCrab"
Filename: "{app}\crab.exe"; Parameters: "setup-admin uninstall --exe ""{app}\crab.exe"""; \
  Verb: "runas"; Flags: shellexec runhidden waituntilterminated; Check: HasSystemSetup; RunOnceId: "DesfazSistema"

[Code]
// Fecha o Crab antes de trocar o crab.exe (atualização). O servidor elevado não aceita o
// taskkill de um instalador comum: primeiro pede pelo canal local (`crab stop`), que também
// fecha as janelas; depois o taskkill pega o que sobrou (versões antigas, sem `stop`).
var
  SetupNeeded: Boolean;

function ExecOk(Cmd, Params: String): Boolean;
var
  Code: Integer;
begin
  Result := Exec(ExpandConstant(Cmd), Params, '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 0);
end;

function RootKey: Integer;
begin
  if IsAdminInstallMode then Result := HKEY_LOCAL_MACHINE else Result := HKEY_CURRENT_USER;
end;

// Instalando para todos: tira a cópia "só para mim" que um atualizador antigo possa ter criado
// nesta conta (ele sempre instalava por usuário).
procedure RemovePerUserCopy;
var
  Uninst: String;
  Code: Integer;
begin
  if IsAdminInstallMode and RegQueryStringValue(HKEY_CURRENT_USER,
    'Software\Microsoft\Windows\CurrentVersion\Uninstall\{15CC3E51-83A5-403B-B8AC-59EFEA2A8EF3}_is1',
    'UninstallString', Uninst) then
    Exec(RemoveQuotes(Uninst), '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART', '', SW_HIDE,
      ewWaitUntilTerminated, Code);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
  Exe: String;
  V: Cardinal;
begin
  Exe := ExpandConstant('{app}\crab.exe');
  if FileExists(Exe) then
    Exec(Exe, 'stop', '', SW_HIDE, ewWaitUntilTerminated, Code);
  // O serviço da tela de senha segura o crab.exe; o `setup-admin` o liga de novo.
  Exec(ExpandConstant('{sys}\sc.exe'), 'stop CrabLogon', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM crab.exe', '', SW_HIDE, ewWaitUntilTerminated, Code);
  RemovePerUserCopy;
  // Já preparado (atualização)? Consultar não pede administrador; só pede se faltar algo, para
  // não mostrar o UAC a cada versão nova. Decidido aqui, antes de o [Registry] gravar a marca.
  SetupNeeded := not (ExecOk('{sys}\schtasks.exe', '/query /tn Crab') and
    ExecOk('{sys}\netsh.exe', 'advfirewall firewall show rule name=Crab'));
  // O serviço da tela de senha (v0.16), só na instalação para todos os usuários.
  if IsAdminInstallMode and not ExecOk('{sys}\sc.exe', 'query CrabLogon') then
    SetupNeeded := True;
  if IsAdminInstallMode and not (RegQueryDWordValue(HKEY_LOCAL_MACHINE, 'Software\Crab',
    'AllUsersTask', V) and (V >= 2)) then
    SetupNeeded := True;
  Result := '';
end;

function NeedsSystemSetup: Boolean;
begin
  Result := SetupNeeded;
end;

function AllUsersFlag(Param: String): String;
begin
  if IsAdminInstallMode then Result := '--all-users' else Result := '';
end;

function DisabledFlag(Param: String): String;
begin
  if WizardIsTaskSelected('autostart') then Result := '' else Result := '--disabled';
end;

function Relaunch: Boolean;
begin
  Result := WizardSilent and (ExpandConstant('{param:RELAUNCH|0}') = '1');
end;

function HasSystemSetup: Boolean;
var
  V: Cardinal;
begin
  Result := (RegQueryDWordValue(RootKey, 'Software\Crab', 'SystemSetup', V) and (V = 1)) or
    (RegQueryDWordValue(RootKey, 'Software\Crab', 'FirewallRule', V) and (V = 1)) or
    (RegQueryDWordValue(HKEY_CURRENT_USER, 'Software\Crab', 'SystemSetup', V) and (V = 1));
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

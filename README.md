<p align="center"><img src="assets/crab.svg" width="112" alt="Crab"></p>

# Crab

Um teclado e um mouse para vários computadores, pela rede. O cursor passa pela borda da tela e o
teclado vai junto. Mesma ideia do Deskflow, feito para o caso que ele atende mal: servidor
Windows, clientes Linux com Wayland.

Estado: **MVP pronto** (fases 0 a 5). Testado com um Windows 11 (VM, teclado ABNT2) e um
Fedora 45 com KDE Plasma 6.8 no Wayland.

## Por que não o Deskflow

| Falha no Deskflow | O que acontecia | Como o Crab resolve |
| --- | --- | --- |
| Tecla duplicada | Uma tecla aparecia 2 ou 3 vezes no cliente | Só `apertou` e `soltou` atravessam; o auto-repeat do Windows é descartado e o cliente repete sozinho. Socket com `TCP_NODELAY` |
| Clipboard | Copiar e colar não atravessava | Portal Clipboard na mesma sessão do controle remoto, sem precisar de janela com foco |
| IP errado | Mostrava o IP da VPN | Cada placa ganha pontos (rota padrão, placa física, rede privada); VPN, WSL, Hyper-V, Docker, `169.254.x.x` e Tailscale ficam de fora |
| IP muda | O cliente perdia o servidor | O cliente acha o servidor por mDNS a cada conexão, pela impressão digital do certificado |

## Instalação

Baixe da [página de releases](https://github.com/herlondf/crab/releases) (ou
`gh release download -R herlondf/crab`; confira com `SHA256SUMS`).

**No Windows (servidor)**: rode `crab-windows-x86_64-setup.exe`. O instalador:

- instala por usuário, sem pedir administrador, em `%LOCALAPPDATA%\Programs\Crab`;
- põe o Crab no menu Iniciar (e, se quiser, na área de trabalho e no PATH);
- liga o início com o Windows, sem janela;
- prepara o Windows: libera o Crab no firewall e faz o servidor iniciar **com privilégios de
  administrador** (uma tarefa agendada no login). É o único passo que pede permissão (um aviso
  do UAC, só na primeira instalação). Sem ele o cliente não conecta, e com um programa aberto
  como administrador em foco (ex.: Delphi) o Windows esconde o teclado e o mouse do Crab;
- abre o Crab no fim.

**Para todos os usuários** (a primeira tela do instalador oferece; pede administrador): o Crab
vai para `C:\Program Files\Crab` e a configuração, o certificado e os pareamentos ficam em
`C:\ProgramData\Crab`, **os mesmos em qualquer conta do Windows**. Parear uma vez vale para
todas, e o Crab sobe sozinho em qualquer conta que entrar. Com mais de uma conta aberta (troca
rápida de usuário), só o Crab da conta que está na tela atende o cliente; o cliente reconecta
sozinho na troca. Quem já usava "só para mim" e reinstala para todos leva o pareamento junto.

O instalador não é assinado: o SmartScreen pede "Mais informações → Executar assim mesmo".
Atualizar é rodar o instalador novo; "Adicionar ou remover programas" desinstala (e tira a
regra do firewall e o início automático). Quem preferir o programa solto tem o
`crab-windows-x86_64.zip`: extraia e rode `crab.exe install`.

**No Linux (cliente)**: um comando só, no terminal (sem sudo):

```sh
curl -fsSL https://raw.githubusercontent.com/herlondf/crab/main/install.sh | sh
```

Ele baixa a versão mais nova, confere com o `SHA256SUMS`, instala e liga o serviço, e instala o
GStreamer do PipeWire (para mostrar a tela no Windows) pelo `apt`, `dnf`, `zypper` ou `pacman`,
se faltar (só isso pede a senha). `CRAB_VERSION=v0.12.0` escolhe uma versão; `CRAB_SEM_TELA=1`
pula o GStreamer. Rodar de novo atualiza.

Ou à mão: extraia `crab-linux-x86_64.tar.gz` e rode

```sh
./crab install
```

Ele copia para `~/.local/bin/crab`, põe o Crab no menu de aplicativos (busque por "crab",
"teclado" ou "mouse") e liga o serviço de usuário `crab.service`. Na primeira vez o KDE (ou
GNOME) pergunta se o Crab pode controlar o teclado e o mouse: aceite, a permissão fica salva.

**Parear**: com os dois rodando, o cliente acha o Windows sozinho e os dois mostram um **código
de 6 dígitos** (no Windows, na janela do Crab e numa caixa; no cliente, numa notificação e na
janela). Se for o mesmo, clique em **Aceitar** no Windows. Depois, na janela do Windows, arraste
o cliente para o lado em que ele fica na sua mesa.

Pronto. Passe o cursor pela borda da tela do Windows, ou aperte `ScrollLock`.

`crab uninstall` desfaz o `crab install` (nos dois sistemas).

### Atualizações

O Crab procura versão nova no GitHub ao iniciar e a cada 4 horas. Quando há uma, aparece uma
faixa na janela ("O Crab X está disponível") e um item na bandeja; no cliente também uma
notificação. **Atualizar agora** baixa o arquivo da release, confere com o `SHA256SUMS` e
instala:

- Windows: roda o instalador em silêncio; o Crab fecha por alguns segundos e volta sozinho.
- Linux: troca `~/.local/bin/crab` e reinicia o serviço.

Nada é instalado sem você pedir.

## Interface

### A janela

Abra pelo menu de aplicativos (Linux), pelo menu Iniciar (Windows) ou clicando no caranguejo
da bandeja. Ela fala com o Crab que está rodando: fechar a janela não derruba nada.

**No Windows (servidor):**

- Conexão: o endereço deste Windows (com botão de copiar), a placa de rede e o estado.
- **Disposição das telas**: arraste o cliente para a esquerda, direita, cima ou baixo do
  Windows. Vale na hora e fica gravado.
- Tecla de troca (ScrollLock, Pause, ...).
- **Pareamento**: quando o cliente pede, aparece um cartão com o código e os botões Aceitar e
  Recusar (a caixa do Windows também aparece; responder num fecha o outro).
- Computadores pareados, com Esquecer.

**No Linux (cliente):**

- Conexão: o estado, Pausar/Retomar e o servidor (automático pela rede ou endereço fixo).
- Servidor pareado, com Esquecer.

Nos dois:

- **Arquivos**: **Enviar arquivos…**, o andamento da cópia (com cancelar) e a pasta dos
  arquivos recebidos (perguntar sempre ou uma pasta fixa).
- **Rede**: a placa (Wi-Fi ou cabo, banda e sinal), a economia de energia do Wi-Fi, a latência
  da última hora e um **teste de 30 s** pela própria conexão do Crab, com um veredito simples.
  **Otimizar** tira o que faz o mouse travar no Wi-Fi: no cliente, desliga a economia de energia
  da placa (e oferece reconectar); no Windows, põe a placa em "Desempenho Máximo" no plano de
  energia, impede o Windows de desligá-la e baixa a agressividade de roaming das placas Intel.
  Os valores originais ficam guardados: **Restaurar padrão** desfaz. `crab rede` mostra o mesmo
  no terminal (`--testar`, `--otimizar`).
- Iniciar com o sistema, encerrar o Crab e o **log ao vivo**, com filtro.

### A bandeja

O caranguejo mostra o estado: vermelho conectado, cinza procurando ou esperando, com ponto âmbar
pareando. O menu tem "Abrir o Crab" e os atalhos mais usados (pausar, lado do cliente, tecla de
troca, esquecer, log, sair). No GNOME a bandeja precisa da extensão AppIndicator.

### Um computador só para o teclado e o mouse (servidor Linux sem tela)

Um computador Linux dedicado (até um notebook velho, sem ambiente gráfico) pode ser o servidor:
o teclado, o mouse (e, numa versão futura, o som e o microfone) ficam ligados **nele**, e todos
os outros computadores, Windows inclusive, viram clientes. Assim nenhum travamento de um
computador de trabalho chega aos outros.

No computador dedicado (Debian, por exemplo, com o usuário no grupo `input`):

```sh
curl -fsSL https://raw.githubusercontent.com/herlondf/crab/main/install.sh | sh
crab install --servidor               # serviço que sobe com o computador
sudo loginctl enable-linger $USER     # sem precisar de login
```

Notebook com a tampa fechada: `HandleLidSwitch=ignore` no `/etc/systemd/logind.conf.d/`.

- Enquanto houver cliente conectado, o teclado e o mouse dele **vão só para os clientes** (o
  próprio computador não recebe). Sem cliente, voltam para ele.
- **Onde fica cada computador**: na janela do Crab de qualquer cliente, em "Computadores do
  servidor", arraste cada um para o lado certo (esquerda, direita, em cima, embaixo), como os
  monitores nas configurações de tela. O cursor passa onde eles se encostam. Ali também fica a
  tecla de troca (`ScrollLock`), que percorre todos. Pelo terminal do servidor: `crab ordem`.
- **Quais dispositivos**: em "Dispositivos do servidor", cada teclado e mouse ligado nele tem uma
  caixa; desmarcado, ele fica só no servidor.
- **Digitar no próprio servidor**: ele aparece no mapa (à esquerda, por padrão); com o cursor
  nele, as teclas vão para o terminal da tela dele (precisa da regra do udev para o `uinput`, que
  o `crab install --servidor` explica).
- **Mouse por UDP** (nas preferências do cliente, ligado por padrão): mais fluido no Wi-Fi.
- **Parear** sem tela: `crab parear` (pelo SSH) mostra o código do pedido e aceita.
- O texto copiado num cliente vai para os outros.

**Windows como cliente**: `crab papel cliente` (pede o UAC uma vez: o cliente roda como
administrador, senão programas abertos como administrador, como o Delphi, não recebem o
teclado). `crab papel servidor` volta. O cliente Windows recebe teclado, mouse, clipboard e
arquivos; a tela e o som do cliente Windows ainda não. Na **tela de senha** do Windows (bloqueio,
login, troca de usuário) o teclado e o mouse também chegam, pelo serviço `CrabLogon` (instalação
para todos os usuários).

## Uso

| Ação | Como |
| --- | --- |
| Ir para outro computador | Cursor pela borda do lado dele ou `ScrollLock` |
| Voltar | Cursor pela borda oposta no outro computador, ou `ScrollLock` |
| Vários computadores | Cada um fica num lado do Windows (direita, esquerda, em cima, embaixo): arraste-os em **Disposição das telas**. O `ScrollLock` passa por todos, na ordem em que conectaram, e volta ao Windows |
| Monitor mais baixo (ou deslocado) | Em **Disposição das telas**, arraste o computador ao longo da borda e puxe as pontas dele: o cursor só passa no trecho da borda onde ele encosta (ex.: só a metade de baixo). Dois computadores podem dividir o mesmo lado, um em cada trecho |
| Copiar e colar | Normal. Texto copiado num lado fica disponível no outro |
| Copiar arquivos | Copie arquivos ou pastas (Explorer, Dolphin) e aperte `Ctrl+V` no outro computador. Ele pergunta onde salvar e copia. Também dá pelo **Enviar arquivos…** da janela e da bandeja, ou por `crab enviar` |

#### Ver a tela de outro computador

Para um computador longe da vista (um notebook fechado num canto, por exemplo):

1. No Crab **dele**, em Preferências, ligue **Mostrar a tela deste computador no servidor**. O
   Crab reinicia e o sistema pede, uma vez, para compartilhar a tela junto com o controle.
2. Ao entrar nele (borda ou `ScrollLock`), a tela dele aparece numa **miniatura** no canto de
   baixo à direita do Windows, por cima de tudo e sem tirar o foco de nada.
3. **`Ctrl+Alt+M`** alterna entre miniatura e **tela cheia** (o Crab lembra a escolha por
   computador). Ao voltar para o Windows, ela some.

No Windows, em **Computadores pareados**, **Ver a tela** desliga isso por computador. A
miniatura vai a 4 quadros por segundo e a tela cheia a 12, em JPEG, por uma conexão separada
(o teclado e o mouse não esperam). Precisa do GStreamer com PipeWire no computador mostrado:
Debian/Ubuntu `sudo apt install gstreamer1.0-pipewire gstreamer1.0-plugins-good`; Fedora
`sudo dnf install pipewire-gstreamer` (o KDE e o GNOME costumam já ter).

#### Som e microfone do servidor

Para usar o headset e o microfone ligados no servidor também nos outros computadores (ex.: uma
chamada no Linux com o microfone USB e o fone Bluetooth do Windows):

1. No Crab **do outro computador**, em Preferências, ligue **Usar o som e o microfone do
   servidor**. O Crab reinicia.
2. Ali aparecem a saída **"Crab (som no servidor)"** e o microfone **"Crab (microfone do
   servidor)"**, que viram os padrões enquanto a opção estiver ligada (desligar volta os de
   antes).
3. O som desse computador toca na saída padrão do servidor, **sempre**, misturado com o som do
   próprio servidor e dos outros computadores. O microfone padrão do servidor chega como o
   microfone "Crab".

O áudio vai sem compressão (PCM 48 kHz; cerca de 1,5 Mbit/s nos dois sentidos), por uma conexão
própria. Quem toca guarda uns 40 ms (o mínimo para os picos do Wi-Fi não virarem cortes) e se reajusta sozinho se acumular mais. Fone Bluetooth tem o atraso próprio dele (150 a 250 ms), que vale também para o som do servidor.
Precisa do `pactl` (pulseaudio-utils) e do GStreamer no Linux; o script de instalação cuida
disso. Por enquanto o servidor precisa ser Windows.

#### Arquivos

- Ao copiar arquivos, vai para o outro lado só a lista de nomes. O conteúdo só atravessa depois
  do `Ctrl+V` (ou do "Enviar"), por uma conexão separada: o mouse e o teclado não travam
  durante a cópia.
- Quem recebe **sempre escolhe a pasta**. Na caixa, "Usar sempre esta pasta" faz os próximos
  irem direto para ela; a janela tem **Perguntar sempre** para voltar.
- Nada é sobrescrito: um nome que já existe vira `nome (1)`.
- Pastas vão inteiras, com subpastas (inclusive vazias). Cada arquivo é conferido pelo SHA-256
  e só ganha o nome final depois de conferido (antes fica como `.crabparcial`).
- Se a rede cair no meio, a cópia **continua de onde parou** (até 5 tentativas). Cancelar apaga
  o arquivo pela metade e mantém os que já chegaram.
- No cliente, o fim da cópia aparece numa notificação; no Windows, a pasta abre com os arquivos
  selecionados.
- Os dois lados precisam do Crab 0.8 ou mais novo. Só entre computadores pareados, pelo mesmo
  TLS do teclado e do mouse.

Arrastando algo (botão do mouse apertado), o cursor não troca de máquina.

### Comandos

| Comando | Faz |
| --- | --- |
| `crab server` | Servidor (Windows). `--client-side left` muda o lado; `--bind` escolhe a placa |
| `crab client` | Cliente (Linux). `--server 192.168.0.10` pula a busca por mDNS |
| `crab gui` | Abre a janela (o Crab precisa estar rodando) |
| `crab open` | Liga o Crab se estiver parado e abre a janela (é o que os atalhos fazem) |
| `crab enviar <arquivos ou pastas>` | Manda ao outro computador (ele pergunta onde salvar) e mostra o andamento |
| `crab rede` | A placa de rede e a latência; `--testar` roda o teste de 30 s, `--otimizar` aplica a otimização |
| `crab papel cliente` / `servidor` | Muda o papel deste computador e refaz o início automático (Windows: um UAC) |
| `crab ordem <nome> ...` | Servidor sem tela: os clientes da esquerda para a direita (sem nomes, mostra) |
| `crab parear` | Mostra o pedido de pareamento e aceita (para o servidor sem tela; `--sim` aceita direto) |
| `crab install --servidor` | Linux: instala como servidor sem tela |
| `crab info` | Placas de rede e a escolhida, certificado, pareamentos, caminho da configuração |
| `crab unpair` | Esquece os pareamentos desta máquina |
| `crab install` / `uninstall` | Liga ou desliga o início automático |

### Configuração

Opcional. Windows: `%APPDATA%\crab\config.toml` (instalado para todos os usuários:
`C:\ProgramData\Crab\config.toml`). Linux: `~/.config/crab/config.toml`.

```toml
[server]
client_side = "right"    # left, right, top, bottom: onde o cliente fica em relação ao Windows
switch_key = "ScrollLock" # ou Pause, PrintScreen, Insert, RightCtrl, F13, F24
bind = "auto"            # ou um IP, ou o nome da placa ("Ethernet", "Wi-Fi")
port = 24801

[client]
server = "auto"          # ou "192.168.0.10" / "192.168.0.10:24801"

[files]
save_dir = "C:\\Users\\voce\\Downloads" # pasta fixa para os recebidos (sem ela, o Crab pergunta)
```

### Problemas comuns

| Sintoma | O que fazer |
| --- | --- |
| `nenhum servidor achado por mDNS` | O servidor está rodando? O firewall do Windows liberou o Crab? Teste com `crab client --server IP` (o IP aparece no log do servidor e em `crab info`) |
| `o certificado do servidor ... não é o do pareamento` | O servidor foi reinstalado ou trocou de máquina. `crab unpair` no cliente e conecte de novo |
| Com o Delphi (ou outro programa aberto como administrador) em foco o Crab para de trocar e o teclado some | O Crab precisa rodar elevado. A janela mostra "O Crab não está rodando como administrador": clique em **Corrigir**. Sem privilégios, o Crab ao menos devolve o foco ao Windows quando um programa elevado ganha o foco |
| O cursor trava no cliente | Na seção **Rede** da janela, rode o teste e clique em **Otimizar** nos dois computadores. Se ainda houver picos, use cabo em um deles |
| Tecla presa ou duplicada | Rode os dois com `RUST_LOG=crab=trace` e compare os eventos `tecla` dos dois lados |
| O cursor não passa para o cliente | Veja `client_side`. Com mais de uma tela no Windows, a borda é a da área de todas as telas |
| Log do servidor em segundo plano | `%LOCALAPPDATA%\crab\crab.log` |
| Log do cliente como serviço | `journalctl --user -u crab -f` (ou "Abrir o log" na bandeja) |
| O KDE pede de novo a permissão de controle remoto | A permissão é por aplicativo: o terminal e o serviço do systemd contam como aplicativos diferentes. Aceite uma vez em cada um |

### Limites conhecidos

- No Windows, telas de UAC, de login e de bloqueio rodam numa área protegida. O hook não pega
  nada ali; nessas telas o teclado fica no Windows.
- O servidor do Windows precisa rodar elevado para enxergar o teclado com programas abertos
  como administrador em foco (o instalador cuida disso).
- Com o foco no cliente, o cursor do Windows fica parado no meio da tela do Windows.
- `Ctrl+Alt+Del` sempre vai para o Windows.
- O clipboard leva texto (até 1 MiB) e arquivos (pelo `Ctrl+V`, ver acima). Imagens copiadas
  ainda não atravessam.
- Colar arquivos é pelo teclado (`Ctrl+V`); o "Colar" do menu do botão direito cola só o que
  já estava no clipboard daquele computador. Arrastar de uma tela para a outra ainda não dá.
- O cliente foi testado no KDE Plasma 6.8. O GNOME tem os mesmos portais (RemoteDesktop com
  `ConnectToEIS` e Clipboard; GNOME 46 ou mais novo, como no Debian 13), mas ainda não foi
  testado. A bandeja no GNOME precisa da extensão AppIndicator.
- Os computadores encostam no Windows (em qualquer trecho de qualquer lado). Um computador
  encostado em outro (um cliente à direita de outro) ainda não dá.
- No Wayland, o texto que o Crab põe no clipboard some se o cliente fechar (o dono do clipboard
  é o processo). Como serviço, ele fica rodando.

## Como funciona

```
 Windows (servidor)                           Linux (cliente)
 ┌──────────────────────────┐                ┌──────────────────────────────┐
 │ hooks LL teclado/mouse   │                │ portal RemoteDesktop         │
 │   └─ máquina de foco ────┼──── TLS 1.3 ───┼─► EIS (reis): teclado,       │
 │ clipboard (sequência) ◄──┼──── TCP 24801 ─┼─► mouse absoluto, rolagem    │
 │ mDNS: anuncia na LAN     │                │ portal Clipboard             │
 └──────────────────────────┘                │ mDNS: procura o servidor     │
                                             └──────────────────────────────┘
```

Um binário só, `crab`, com o código de cada sistema atrás de `#[cfg(...)]`.

- **Teclado**: o hook pega o scancode físico e o servidor converte para keycode do evdev
  (`src/keymap.rs`). O layout do cliente decide o caractere, então os dois precisam estar em
  ABNT2. O Windows manda um `Ctrl` falso junto com o `AltGr` e `Shift` falsos com as setas
  quando o NumLock está ligado; o Crab descarta esses.
- **Foco** (`src/server/focus.rs`): uma tecla apertada de um lado é solta do mesmo lado, mesmo
  se o foco trocar no meio. Ao devolver o foco, o cliente solta tudo que estiver apertado.
- **Mouse**: o servidor guarda a posição do cursor no cliente (o cliente informa as telas pelas
  regiões do dispositivo absoluto do EIS) e manda posições absolutas. Por isso sabe sozinho
  quando o cursor volta pela borda.
- **Segurança**: cada máquina tem um certificado próprio. TLS 1.3 com certificado dos dois
  lados; cada um guarda a impressão digital do outro no pareamento. O código de 6 dígitos sai
  das duas impressões: um intermediário teria certificados próprios e os códigos não bateriam.
- **Queda**: ping a cada 2 s. Sem resposta por 7 s, o servidor devolve o foco ao Windows e o
  cliente solta as teclas e reconecta.

### Protocolo

Mensagens com tamanho (`u32`) e `postcard`, dentro do TLS (`src/proto.rs`):
`Hello`, `Welcome`, `PairPending`, `Rejected`, `Enter`, `Leave`, `Key`, `Button`, `Motion`,
`Scroll`, `Clipboard`, `Ping`, `Pong` e, para arquivos, `Features`, `FilesOffer`, `PasteFiles`,
`Pull` e `DataOpen` (a primeira mensagem de uma conexão de dados, no lugar do `Hello`). O
servidor anuncia que entende arquivos no `Welcome` (versão 2); o cliente responde com
`Features`. Assim um Crab antigo de um dos lados continua funcionando, só sem arquivos.

### O que aprendemos na Fase 0

- No KDE, `SelectionRead` de um tipo que não está no clipboard **fica sem resposta** (o portal
  registra o erro mas não responde). O Crab acompanha `SelectionOwnerChanged` e só pede tipos
  oferecidos.
- O EIS do KDE oferece um dispositivo de ponteiro absoluto com as regiões das telas, o que
  permite o servidor guardar a posição do cursor.

## Identidade visual

O caranguejo é `assets/crab.svg`. `scripts/icons.sh` gera dele o ícone do `crab.exe`
(`assets/crab.ico`) e os da bandeja (`assets/icons/`, um por estado e tamanho).

## Desenvolvimento

```sh
cargo test                     # máquina de foco, mapa de teclas, protocolo, TLS, placas
cargo clippy --all-targets
```

Binário do Windows a partir do Linux, com [Zig](https://ziglang.org) e
[cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild):

```sh
rustup target add x86_64-pc-windows-gnu
cargo zigbuild --release --target x86_64-pc-windows-gnu
```

O CI (`.github/workflows/ci.yml`) roda formato, lints e testes no Linux e no Windows e gera os
pacotes dos dois sistemas.

### Releases

Todo push no `main` que passa na CI vira release quando a versão do `Cargo.toml` ainda não tem
tag, como no Spider e no Raven. Para publicar uma versão nova:

```sh
scripts/bump-version.sh 0.2.0
git commit -am "Versão 0.2.0" && git push   # no main
```

A CI cria a tag `v0.2.0` e a release com o `.zip` do Windows, o `.tar.gz` do Linux, o
`SHA256SUMS` e as notas (como instalar e os commits desde a release anterior).

**Servidor de demonstração**: fora do Windows, `crab server` não captura nada; quando um
cliente entra ele digita um texto por teclas físicas ABNT2, faz um quadrado com o mouse e manda
um texto para o clipboard. Serve para testar o cliente sem o Windows:

```sh
crab server --yes --bind 127.0.0.1   # aceita o pareamento sem perguntar
crab client --server 127.0.0.1       # em outro terminal, com o foco num editor
```

`crab probe` (escondido) é o teste da Fase 0: abre o portal, digita "a", move o mouse e testa o
clipboard.

## Depois do MVP

Escolhidos para depois da Fase 5, nesta ordem.

### 1. Som segue o foco

O fone Bluetooth fica pareado no Windows. O Crab toca o áudio do cliente nele pela rede.

- Linux: captura a saída pelo PipeWire (um sink virtual "Crab"), codifica em Opus e envia.
- Windows: decodifica e toca pelo WASAPI no dispositivo padrão.
- Atraso esperado: 40 a 80 ms. Serve para vídeo e música.
- Microfone no caminho de volta (Windows para o cliente) fica numa segunda etapa. Só é preciso para
  chamadas no cliente.
- Crates: `pipewire`, `opus`, `cpal` (lado Windows).
- Tempo estimado: 1 semana de noites. Mais 3 noites para o microfone.

### 2. Travar e destravar juntos

`Win+L` no Windows também bloqueia o cliente. Ao destravar o Windows, o cliente não destrava
sozinho, por segurança: ele só volta a aceitar entrada do Crab.

- Windows: `WTSRegisterSessionNotification` avisa o bloqueio.
- Linux: `loginctl lock-session`.
- Tempo estimado: 1 noite.

### 3. Arrastar arquivo entre as telas

Copiar e colar arquivos já existe (`Ctrl+V`, ver **Uso**). Falta o arrastar: arrastar um
arquivo até a borda envia o arquivo pelo mesmo caminho.

- Windows: detectar arrasto em andamento (`DoDragDrop` de outro app) quando o cursor sai pela borda.
- Linux: o caminho inverso precisa ser pensado. O GNOME não deixa um app sem janela ler o arrasto.
- Soltar direto dentro de uma janela do outro lado fica para quando o Wayland permitir.
- Tempo estimado: 1 semana de noites. Maior risco entre os três.

### 4. Ligar o cliente pela borda

O cursor chega na borda e o cliente não responde: o servidor manda Wake-on-LAN para o MAC do
cliente, guardado no pareamento. O cursor fica no Windows até o cliente conectar.

- Linux: ligar o WoL na placa (`nmcli connection modify <con> 802-3-ethernet.wake-on-lan magic`).
- Só funciona com cabo, na maioria das placas.
- Tempo estimado: 1 noite.

### 5. Atalhos que agem do outro lado

Dois modos.

**Comando remoto.** Um atalho no Windows roda um comando no cliente sem mover o cursor. Exemplo:
`Ctrl+Alt+T` abre um terminal no cliente.

**Tradução de atalhos.** Com o foco no cliente, os atalhos do Windows que você já usa fazem o
equivalente lá. Exemplos: `Win+E` abre o Nautilus, `Win+Shift+S` abre a captura de tela,
`Win+L` bloqueia.

Os dois vêm do arquivo de configuração **do cliente**:

```toml
[remote]          # comando remoto: vale com o foco em qualquer lado
"ctrl+alt+t" = "gnome-terminal"

[translate]       # tradução: vale só com o foco no cliente
"win+e"       = "nautilus"
"win+shift+s" = "gnome-screenshot -i"
"win+l"       = "loginctl lock-session"
```

Segurança: o servidor só manda o atalho apertado. Quem decide o comando é o cliente, pela própria
configuração. Uma conexão nunca consegue mandar um comando qualquer para ser executado.

O Crab já vem com uma tabela padrão de traduções para os atalhos mais comuns do Windows. O
usuário troca ou apaga qualquer linha.

- Tempo estimado: 2 noites.

### 6. Histórico de clipboard dos dois PCs

Um histórico só, com o que foi copiado nas duas máquinas, com busca. Abre por um atalho
(padrão: `Win+Shift+V`) na máquina que está com o foco.

- Guarda os últimos 100 textos em memória. Não grava em disco por padrão, porque o clipboard tem senha.
- Precisa de uma janela pequena nos dois sistemas. É o primeiro item que exige interface gráfica.
- Tempo estimado: 3 noites.


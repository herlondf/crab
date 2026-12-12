# Crab

Um teclado e um mouse para dois computadores, pela rede. O cursor passa pela borda da tela e o
teclado vai junto. Mesma ideia do Deskflow, feito para o caso que ele atende mal: servidor
Windows, cliente Fedora com Wayland.

Estado: **proposta**. Nada implementado ainda.

## Por que não o Deskflow

Usamos o Deskflow entre um Windows 11 e um Fedora (GNOME, Wayland). Funcionou, com estas falhas:

| Falha | O que acontece | O que a gente supõe |
| --- | --- | --- |
| Tecla duplicada | Uma tecla aparece 2 ou 3 vezes no Fedora | O "soltar tecla" chega atrasado e o app no Wayland repete sozinho |
| Clipboard | Copiar e colar não atravessa | O Wayland não deixa um app comum ler ou escrever o clipboard sem foco |
| IP errado | A tela mostrou o IP da VPN, não o da rede de casa | O programa pega a primeira placa de rede, não a da LAN |
| IP muda | Se o DHCP trocar o IP, o cliente perde o servidor | Não existe descoberta automática |

Corrigir isso no Deskflow exige mexer num projeto C++ grande. O Crab começa pequeno e resolve
estes quatro pontos desde o início.

## Escopo

**Dentro**

- Um servidor Windows 11 (onde ficam o teclado e o mouse físicos).
- Um cliente Fedora com GNOME no Wayland.
- Teclado, mouse (movimento, botões, rolagem) e clipboard de texto.

**Fora, por enquanto**

- macOS, X11, mais de um cliente, cliente Windows, servidor Linux.
- Arrastar arquivos, clipboard de imagem.
- Interface gráfica. A configuração é um arquivo TOML e a linha de comando.

## Requisitos

### Funcionais

| # | Requisito |
| --- | --- |
| RF01 | O servidor captura teclado e mouse no Windows e, quando o foco está no cliente, não deixa as teclas chegarem ao Windows. |
| RF02 | O cliente injeta teclado e mouse no Fedora Wayland. |
| RF03 | O cursor troca de máquina ao passar pela borda configurada (ex.: direita do Windows leva ao Fedora). |
| RF04 | Um atalho troca de máquina sem usar o mouse (padrão: `ScrollLock`). |
| RF05 | Ao trocar de máquina, todas as teclas e botões apertados são soltos do lado que perdeu o foco. Nenhuma tecla fica presa. |
| RF06 | O clipboard de texto sincroniza nos dois sentidos. |
| RF07 | O cliente acha o servidor na rede sozinho (mDNS). Também aceita IP fixo no arquivo de configuração. |
| RF08 | O servidor escuta só na placa da rede local e mostra esse IP. Ignora VPN, WSL, Hyper-V e endereços `169.254.x.x`. |
| RF09 | Se a conexão cair, o cliente reconecta sozinho e o foco volta para o Windows. |
| RF10 | Pareamento na primeira conexão: o cliente mostra um código curto, o servidor confirma. Depois disso, conecta direto. |
| RF11 | Teclado ABNT2 correto no cliente: `ç`, acentos com tecla morta (`´`, `~`, `^`, `` ` ``, `¨`), `AltGr` e a tecla `/?` do ABNT2 chegam certos no Fedora. O Crab envia a tecla física e o layout do Fedora decide o caractere, então os dois precisam estar em ABNT2. Teste fixo: digitar `ação, pão, über, à, 1/2?` e comparar. |

### Não funcionais

| # | Requisito |
| --- | --- |
| RNF01 | Tecla sem duplicar: só `press` e `release` são enviados. A repetição fica com o sistema do cliente. |
| RNF02 | Latência da tecla abaixo de 10 ms na LAN cabeada. Socket com `TCP_NODELAY`. |
| RNF03 | Tráfego criptografado. Teclado passa senha; texto puro na rede não é aceitável. |
| RNF04 | Um binário por sistema, sem instalar runtime. |
| RNF05 | Servidor inicia com o login do Windows. Cliente roda como serviço de usuário do systemd. |
| RNF06 | Log com nível ajustável (`RUST_LOG`) para diagnosticar atraso e tecla duplicada. |

### Limites conhecidos

- No Windows, telas de UAC e de login rodam numa área protegida. O hook de teclado não pega nada
  ali. Nessas telas, o teclado fica no Windows.
- No Wayland, injetar entrada exige a permissão de controle remoto do GNOME. O usuário aceita uma
  vez; a permissão fica salva pelo portal (`persist_mode`).

## Arquitetura

```
 Windows (servidor)                         Fedora (cliente)
 ┌──────────────────────┐                  ┌──────────────────────────┐
 │ hooks LL teclado/mouse│                  │ portal RemoteDesktop     │
 │        │              │   TLS / TCP      │   └─ libei (injeção)     │
 │   máquina de foco ────┼──────────────────┼─► eventos                │
 │        │              │   24801          │                          │
 │ clipboard Win32 ◄─────┼──────────────────┼─► portal Clipboard       │
 │ mDNS anúncio          │                  │ mDNS busca               │
 └──────────────────────┘                  └──────────────────────────┘
```

Um binário só, `crab`, com dois modos: `crab server` e `crab client`. O código de cada sistema
fica atrás de `#[cfg(target_os = ...)]`.

### Protocolo

Mensagens com tamanho no começo, serializadas com `postcard`. Rascunho:

```rust
enum Msg {
    Hello { version: u16, name: String },
    Enter { x: f64, y: f64 },        // foco foi para o cliente
    Leave,                           // foco voltou para o servidor
    Key { code: u32, pressed: bool },// evdev keycode, já convertido no servidor
    Button { code: u32, pressed: bool },
    Motion { dx: f64, dy: f64 },
    Scroll { dx: f64, dy: f64 },
    Clipboard { text: String },
    Ping,
}
```

A conversão de tecla (scancode do Windows para keycode evdev do Linux) fica no servidor. Assim o
cliente só repassa.

## Stack

| Parte | Escolha | Motivo |
| --- | --- | --- |
| Linguagem | Rust estável | Pedido do projeto. Binário único, sem runtime. |
| Async | `tokio` | Rede, timers e reconexão. |
| Criptografia | `rustls` + `tokio-rustls`, certificado próprio com fingerprint fixado no pareamento | TLS padrão, sem CA. |
| Serialização | `serde` + `postcard` | Mensagens pequenas e rápidas. |
| Captura no Windows | `windows` (crate oficial): `SetWindowsHookExW` com `WH_KEYBOARD_LL` e `WH_MOUSE_LL` | API do próprio Windows. |
| Clipboard no Windows | `arboard` | Já resolve a API Win32. |
| Injeção no Fedora | `ashpd` (portal RemoteDesktop, `ConnectToEIS`) + `reis` (libei em Rust puro) | Caminho oficial do GNOME no Wayland. |
| Clipboard no Fedora | `ashpd`, portal Clipboard da mesma sessão RemoteDesktop | Único jeito sem foco de janela no GNOME. **Validar primeiro.** |
| Descoberta | `mdns-sd` | mDNS em Rust puro, Windows e Linux. |
| Configuração | `serde` + `toml`, `clap` para a linha de comando | Simples. |
| Log | `tracing` + `tracing-subscriber` | Filtro por `RUST_LOG`. |

## Riscos

| Risco | Como verificar | Plano B |
| --- | --- | --- |
| `reis` ou o portal não funcionarem na versão do GNOME do Fedora | Fase 0: injetar uma tecla | Usar `libei` em C via FFI, ou `uinput` (exige permissão em `/dev/uinput`) |
| Portal Clipboard indisponível ou exigindo foco | Fase 0: ler e escrever um texto | `wl-clipboard` com janela invisível, ou extensão do GNOME |
| Tecla duplicada mesmo com `TCP_NODELAY` | Medir no log o tempo entre `press` e `release` | Enviar `release` com prioridade e checar a fila do cliente |

## Fases

| Fase | Entrega | Onde | Tempo estimado |
| --- | --- | --- | --- |
| 0 | Prova no Fedora: abrir sessão do portal, injetar "a", ler e escrever o clipboard | Fedora | 1 noite |
| 1 | Protocolo + TLS + cliente injetando teclas que vêm de um servidor de teste | Fedora | 1 a 2 noites |
| 2 | Captura de teclado no Windows + troca pelo atalho `ScrollLock` | Windows | 2 noites |
| 3 | Mouse + troca pela borda da tela | Os dois | 2 noites |
| 4 | Clipboard de texto nos dois sentidos | Os dois | 1 a 2 noites |
| 5 | mDNS, escolha da placa de rede, pareamento, início automático | Os dois | 2 noites |

Total: umas 2 semanas de noites. A Fase 0 decide se o plano segue como está.

## Depois do MVP

Escolhidos para depois da Fase 5, nesta ordem.

### 1. Som segue o foco

O fone Bluetooth fica pareado no Windows. O Crab toca o áudio do Fedora nele pela rede.

- Fedora: captura a saída pelo PipeWire (um sink virtual "Crab"), codifica em Opus e envia.
- Windows: decodifica e toca pelo WASAPI no dispositivo padrão.
- Atraso esperado: 40 a 80 ms. Serve para vídeo e música.
- Microfone no caminho de volta (Windows para Fedora) fica numa segunda etapa. Só é preciso para
  chamadas no Fedora.
- Crates: `pipewire`, `opus`, `cpal` (lado Windows).
- Tempo estimado: 1 semana de noites. Mais 3 noites para o microfone.

### 2. Travar e destravar juntos

`Win+L` no Windows também bloqueia o Fedora. Ao destravar o Windows, o Fedora não destrava
sozinho, por segurança: ele só volta a aceitar entrada do Crab.

- Windows: `WTSRegisterSessionNotification` avisa o bloqueio.
- Fedora: `loginctl lock-session`.
- Tempo estimado: 1 noite.

### 3. Arrastar arquivo entre as telas

Primeira versão, sem drag and drop real no Wayland: arrastar um arquivo até a borda envia o
arquivo. Ele cai em `~/Downloads/Crab` do outro lado e aparece uma notificação.

- Windows: detectar arrasto em andamento (`DoDragDrop` de outro app) quando o cursor sai pela borda.
- Fedora: o caminho inverso precisa ser pensado. O GNOME não deixa um app sem janela ler o arrasto.
- Soltar direto dentro de uma janela do outro lado fica para quando o Wayland permitir.
- Tempo estimado: 1 semana de noites. Maior risco entre os três.

### 4. Ligar o Fedora pela borda

O cursor chega na borda e o cliente não responde: o servidor manda Wake-on-LAN para o MAC do
cliente, guardado no pareamento. O cursor fica no Windows até o cliente conectar.

- Fedora: ligar o WoL na placa (`nmcli connection modify <con> 802-3-ethernet.wake-on-lan magic`).
- Só funciona com cabo, na maioria das placas.
- Tempo estimado: 1 noite.

### 5. Atalhos que agem do outro lado

Dois modos.

**Comando remoto.** Um atalho no Windows roda um comando no Fedora sem mover o cursor. Exemplo:
`Ctrl+Alt+T` abre um terminal no Fedora.

**Tradução de atalhos.** Com o foco no Fedora, os atalhos do Windows que você já usa fazem o
equivalente lá. Exemplos: `Win+E` abre o Nautilus, `Win+Shift+S` abre a captura de tela,
`Win+L` bloqueia.

Os dois vêm do arquivo de configuração **do cliente**:

```toml
[remote]          # comando remoto: vale com o foco em qualquer lado
"ctrl+alt+t" = "gnome-terminal"

[translate]       # tradução: vale só com o foco no Fedora
"win+e"       = "nautilus"
"win+shift+s" = "gnome-screenshot -i"
"win+l"       = "loginctl lock-session"
```

Segurança: o servidor só manda o atalho apertado. Quem decide o comando é o Fedora, pela própria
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

## Próximo passo (sessão no Fedora)

1. Conferir a versão: `gnome-shell --version` e `rpm -q xdg-desktop-portal xdg-desktop-portal-gnome`.
2. `cargo new` neste repositório e fazer a Fase 0: um `main.rs` que abre a sessão RemoteDesktop
   pelo `ashpd`, conecta no EIS pelo `reis` e digita "a".
3. Na mesma sessão, testar o portal Clipboard.

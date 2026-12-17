//! Arquivos entre os dois computadores: copiar num, Ctrl+V no outro (ou "Enviar arquivos…").
//!
//! - Ao copiar arquivos, o lado dono manda só a **oferta** (`FilesOffer`: nomes e tamanho).
//! - O servidor vê todas as teclas. Num Ctrl+V do lado oposto ao da última cópia de arquivos,
//!   ele engole o V e o lado que vai receber pergunta onde salvar (ou usa a pasta fixa).
//! - O conteúdo vai por uma **conexão de dados** separada (mesmo TLS com o certificado
//!   pareado), aberta sempre pelo cliente: `DataOpen { client_sends }` diz o sentido. Assim o
//!   teclado e o mouse não esperam a cópia.
//!
//! Na conexão de dados quem envia manda a lista (`Manifest`); quem recebe pede a partir de um
//! arquivo e de um byte (`Get`), o que permite retomar depois de uma queda. Cada arquivo chega
//! num `.crabparcial`, é conferido pelo SHA-256 e só então ganha o nome final.

use std::{
    path::{Component, Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt};
use tracing::{debug, info, warn};

use crate::proto::{self, Msg};

const CHUNK: usize = 256 * 1024;
/// Sem nada da outra ponta por esse tempo, a conexão de dados é dada como morta.
const IDLE: Duration = Duration::from_secs(60);
/// Ao montar a oferta, o tamanho total é calculado até esse número de entradas.
const SIZE_SCAN_LIMIT: usize = 200_000;
const PARTIAL: &str = "crabparcial";

// ------------------------------------------------------------------------------- mensagens

/// Uma entrada da lista: caminho relativo com `/`, tamanho, e se é pasta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub dir: bool,
}

/// Mensagens da conexão de dados.
#[derive(Debug, Serialize, Deserialize)]
enum Data {
    Manifest(Vec<Entry>),
    /// Manda tudo a partir do arquivo `index`, começando no byte `offset` dele.
    Get {
        index: u32,
        offset: u64,
    },
    Chunk(Vec<u8>),
    /// Fim de um arquivo, com o SHA-256 do arquivo inteiro.
    FileEnd([u8; 32]),
    /// Fim de tudo (quem envia) e confirmação (quem recebe).
    Done,
    /// Desistência com motivo.
    Error(String),
}

async fn read_data<R: AsyncRead + Unpin>(r: &mut R) -> Result<Data> {
    match tokio::time::timeout(IDLE, proto::read_frame::<_, Data>(r)).await {
        Ok(Ok(Some(Data::Error(e)))) => {
            Err(Stop(format!("o outro computador desistiu: {e}")).into())
        }
        Ok(Ok(Some(d))) => Ok(d),
        Ok(Ok(None)) => bail!("a conexão de dados fechou"),
        Ok(Err(e)) => Err(e),
        Err(_) => bail!("a conexão de dados parou"),
    }
}

async fn write_data<W: AsyncWrite + Unpin>(w: &mut W, d: &Data) -> Result<()> {
    tokio::time::timeout(IDLE, proto::write_frame(w, d))
        .await
        .context("a conexão de dados parou")?
        .context("a conexão de dados caiu (cancelado no outro computador?)")
}

// ----------------------------------------------------------------------- ofertas e Ctrl+V

struct LocalOffer {
    id: u64,
    paths: Vec<PathBuf>,
    names: Vec<String>,
    total: u64,
    /// Servidor: o outro lado pode buscar (houve Ctrl+V lá ou "Enviar arquivos").
    authorized: bool,
}

/// Um computador do outro lado (no cliente, o servidor é sempre o 1).
pub type PeerId = u64;

/// O que o outro lado copiou.
#[derive(Debug, Clone)]
pub struct RemoteOffer {
    /// Quem copiou.
    pub from: PeerId,
    pub id: u64,
    pub names: Vec<String>,
    pub total: u64,
}

/// A última cópia, dos dois lados (o servidor decide o Ctrl+V por ela).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Latest {
    Other,
    LocalFiles(u64),
    RemoteFiles(u64),
}

static LOCAL: Mutex<Option<LocalOffer>> = Mutex::new(None);
static REMOTE: Mutex<Option<RemoteOffer>> = Mutex::new(None);
static LATEST: Mutex<Latest> = Mutex::new(Latest::Other);
/// Para onde vão as mensagens ao outro lado.
enum Outbox {
    /// Cliente: tudo vai para o servidor.
    Single(tokio::sync::mpsc::UnboundedSender<Msg>),
    /// Servidor: cada mensagem com o cliente de destino.
    Many(tokio::sync::mpsc::UnboundedSender<(PeerId, Msg)>),
}
static OUTBOX: Mutex<Option<Outbox>> = Mutex::new(None);
/// Quem do outro lado entende arquivos, com o nome.
static PEERS: Mutex<std::collections::BTreeMap<PeerId, String>> =
    Mutex::new(std::collections::BTreeMap::new());
/// Servidor: o último cliente com o foco (destino do "Enviar arquivos…").
static LAST_FOCUS: Mutex<Option<PeerId>> = Mutex::new(None);

/// Cliente: o canal para o servidor. Chamar de dentro do runtime.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn set_outbox(tx: tokio::sync::mpsc::UnboundedSender<Msg>) {
    *OUTBOX.lock().unwrap() = Some(Outbox::Single(tx));
    remember_runtime();
}

/// Servidor: o canal da captura (cada mensagem com o destino). Chamar de dentro do runtime.
pub fn set_outbox_many(tx: tokio::sync::mpsc::UnboundedSender<(PeerId, Msg)>) {
    *OUTBOX.lock().unwrap() = Some(Outbox::Many(tx));
    remember_runtime();
}

fn remember_runtime() {
    if let Ok(h) = tokio::runtime::Handle::try_current() {
        let _ = RUNTIME.set(h);
    }
}

static RUNTIME: std::sync::OnceLock<tokio::runtime::Handle> = std::sync::OnceLock::new();

/// Um computador do outro lado conectou e entende arquivos (`Some(nome)`), ou saiu.
pub fn set_peer(id: PeerId, name: Option<&str>) {
    let mut peers = PEERS.lock().unwrap();
    match name {
        Some(n) => {
            peers.insert(id, n.to_owned());
        }
        None => {
            peers.remove(&id);
            let mut remote = REMOTE.lock().unwrap();
            if remote.as_ref().is_some_and(|o| o.from == id) {
                *remote = None;
            }
        }
    }
}

#[cfg(test)]
fn set_peer_supports(ok: bool) {
    set_peer(1, ok.then_some("teste"));
}

pub fn peer_name(id: PeerId) -> String {
    PEERS.lock().unwrap().get(&id).cloned().unwrap_or_default()
}

/// Servidor: o foco foi para este cliente.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn note_focus(id: PeerId) {
    *LAST_FOCUS.lock().unwrap() = Some(id);
}

/// Servidor: para quem vai o "Enviar arquivos…": o último com o foco, senão o primeiro.
fn send_target() -> Option<PeerId> {
    let peers = PEERS.lock().unwrap();
    let last = *LAST_FOCUS.lock().unwrap();
    last.filter(|id| peers.contains_key(id))
        .or_else(|| peers.keys().next().copied())
}

/// Roda no runtime do Crab (de qualquer thread, inclusive do hook).
pub fn spawn(fut: impl std::future::Future<Output = ()> + Send + 'static) {
    match RUNTIME.get() {
        Some(h) => {
            h.spawn(fut);
        }
        None => warn!("arquivos: sem runtime"),
    }
}

/// Erro que não adianta tentar de novo (o outro lado desistiu, a lista mudou...).
#[derive(Debug)]
pub struct Stop(pub String);

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Stop {}

fn retryable(err: &anyhow::Error) -> bool {
    !cancelled() && err.downcast_ref::<Stop>().is_none()
}

pub fn peer_supports() -> bool {
    !PEERS.lock().unwrap().is_empty()
}

/// Manda a um computador do outro lado (`None`: a todos os que entendem arquivos). `false`
/// se não deu.
pub fn send_msg(to: Option<PeerId>, msg: Msg) -> bool {
    let peers: Vec<PeerId> = {
        let known = PEERS.lock().unwrap();
        match to {
            Some(id) if known.contains_key(&id) => vec![id],
            Some(_) => Vec::new(),
            None => known.keys().copied().collect(),
        }
    };
    if peers.is_empty() {
        return false;
    }
    match OUTBOX.lock().unwrap().as_ref() {
        Some(Outbox::Single(tx)) => tx.send(msg).is_ok(),
        Some(Outbox::Many(tx)) => peers
            .into_iter()
            .all(|id| tx.send((id, msg.clone())).is_ok()),
        None => false,
    }
}

fn new_id() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    );
    h.finish() | 1
}

/// Texto copiado deste lado ou do outro: um Ctrl+V volta a ser só um Ctrl+V.
pub fn note_text() {
    *LATEST.lock().unwrap() = Latest::Other;
}

/// Arquivos copiados (ou escolhidos em "Enviar arquivos") aqui: guarda a oferta e devolve a
/// mensagem para o outro lado. Calcula o tamanho total, então não chame de dentro de um hook.
pub fn offer_local(paths: Vec<PathBuf>) -> Msg {
    let id = new_id();
    let names: Vec<String> = paths
        .iter()
        .map(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.display().to_string())
        })
        .collect();
    let total = total_size(&paths);
    info!(
        itens = paths.len(),
        total, "arquivos copiados neste computador"
    );
    *LOCAL.lock().unwrap() = Some(LocalOffer {
        id,
        paths,
        names: names.clone(),
        total,
        authorized: false,
    });
    *LATEST.lock().unwrap() = Latest::LocalFiles(id);
    Msg::FilesOffer { id, names, total }
}

/// Arquivos copiados no outro lado (`from`).
pub fn offer_remote(from: PeerId, id: u64, names: Vec<String>, total: u64) {
    info!(
        itens = names.len(),
        total, "arquivos copiados no outro computador"
    );
    *REMOTE.lock().unwrap() = Some(RemoteOffer {
        from,
        id,
        names,
        total,
    });
    *LATEST.lock().unwrap() = Latest::RemoteFiles(id);
}

pub fn remote_offer(id: u64) -> Option<RemoteOffer> {
    REMOTE.lock().unwrap().clone().filter(|o| o.id == id)
}

/// O que um Ctrl+V faz agora (decidido no servidor). `remote_focus`: o teclado está no outro
/// computador.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))] // o Ctrl+V é decidido no hook do Windows
pub enum Paste {
    /// Ctrl+V normal.
    Pass,
    /// Os arquivos copiados aqui vão para o outro lado (oferta `id`).
    Send(u64),
    /// Os arquivos copiados lá vêm para cá.
    Receive(u64),
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn paste_action(remote_focus: bool) -> Paste {
    if !peer_supports() {
        return Paste::Pass;
    }
    match (*LATEST.lock().unwrap(), remote_focus) {
        (Latest::LocalFiles(id), true) => Paste::Send(id),
        (Latest::RemoteFiles(id), false) => Paste::Receive(id),
        _ => Paste::Pass,
    }
}

/// Deixa o computador `to` buscar a oferta local `id` (e avisa para ele perguntar onde salvar).
pub fn authorize_and_paste(id: u64, to: PeerId) {
    let offer = LOCAL
        .lock()
        .unwrap()
        .as_mut()
        .filter(|o| o.id == id)
        .map(|o| {
            o.authorized = true;
            (o.names.clone(), o.total)
        });
    // A oferta vai de novo: o outro lado pode ter conectado depois da cópia.
    if let Some((names, total)) = offer {
        send_msg(Some(to), Msg::FilesOffer { id, names, total });
        send_msg(Some(to), Msg::PasteFiles { id });
    }
}

/// Os caminhos da oferta local `id`, se ela ainda for a atual (e autorizada, quando pedido).
pub fn local_paths(id: u64, need_authorized: bool) -> Option<Vec<PathBuf>> {
    LOCAL
        .lock()
        .unwrap()
        .as_ref()
        .filter(|o| o.id == id && (o.authorized || !need_authorized))
        .map(|o| o.paths.clone())
}

/// "Enviar arquivos…": oferece e já pede ao outro lado para receber.
pub fn send_paths(paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let Some(to) = send_target() else {
        warn!(
            "o outro computador não está conectado ou não recebe arquivos (atualize o Crab dele)"
        );
        return;
    };
    let msg = offer_local(paths);
    let Msg::FilesOffer { id, .. } = &msg else {
        unreachable!()
    };
    let id = *id;
    send_msg(None, msg);
    authorize_and_paste(id, to);
}

// ------------------------------------------------------------------ andamento, para a janela

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TransferState {
    Running,
    Done,
    Failed(String),
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransferView {
    /// Número da transferência (cresce a cada uma; `crab enviar` acompanha a sua por ele).
    pub seq: u64,
    /// Enviando (`true`) ou recebendo.
    pub sending: bool,
    /// Arquivo atual.
    pub current: String,
    pub done: u64,
    pub total: u64,
    pub files_done: u32,
    pub files_total: u32,
    /// Bytes por segundo, em média.
    pub rate: u64,
    pub state: TransferState,
    /// Recebendo: a pasta onde os arquivos ficaram.
    pub dest: Option<String>,
    /// Recebendo: o primeiro item salvo (para abrir a pasta com ele selecionado).
    pub first: Option<String>,
}

static TRANSFER: Mutex<Option<TransferView>> = Mutex::new(None);
static CANCEL: AtomicBool = AtomicBool::new(false);
static STARTED: Mutex<Option<Instant>> = Mutex::new(None);

pub fn view() -> Option<TransferView> {
    TRANSFER.lock().unwrap().clone()
}

pub fn cancel() {
    if view().is_some_and(|v| v.state == TransferState::Running) {
        info!("transferência cancelada");
        CANCEL.store(true, Ordering::SeqCst);
    }
}

fn cancelled() -> bool {
    CANCEL.load(Ordering::SeqCst)
}

fn begin(sending: bool, dest: Option<&Path>) {
    CANCEL.store(false, Ordering::SeqCst);
    *STARTED.lock().unwrap() = Some(Instant::now());
    let seq = TRANSFER.lock().unwrap().as_ref().map_or(1, |v| v.seq + 1);
    *TRANSFER.lock().unwrap() = Some(TransferView {
        seq,
        sending,
        current: String::new(),
        done: 0,
        total: 0,
        files_done: 0,
        files_total: 0,
        rate: 0,
        state: TransferState::Running,
        dest: dest.map(|d| d.display().to_string()),
        first: None,
    });
}

fn update(f: impl FnOnce(&mut TransferView)) {
    let elapsed = STARTED
        .lock()
        .unwrap()
        .map_or(0.0, |t| t.elapsed().as_secs_f64());
    if let Some(v) = TRANSFER.lock().unwrap().as_mut() {
        f(v);
        if elapsed > 0.5 {
            v.rate = (v.done as f64 / elapsed) as u64;
        }
    }
}

/// Termina o andamento: `Ok` vira concluído; erro vira falha ou cancelado.
pub fn finish(result: &Result<()>) {
    update(|v| {
        v.state = match result {
            Ok(()) => TransferState::Done,
            Err(_) if cancelled() => TransferState::Cancelled,
            Err(e) => TransferState::Failed(format!("{e:#}")),
        }
    });
}

pub fn is_running() -> bool {
    view().is_some_and(|v| v.state == TransferState::Running)
}

// ---------------------------------------------------------------------------- tamanhos

pub fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else if v < 10.0 {
        format!("{:.1} {}", v, UNITS[u]).replace('.', ",")
    } else {
        format!("{:.0} {}", v, UNITS[u])
    }
}

/// "relatorio.pdf" ou "3 itens".
pub fn describe(names: &[String], total: u64) -> String {
    let what = match names {
        [one] => format!("\"{one}\""),
        many => format!("{} itens", many.len()),
    };
    if total > 0 {
        format!("{what} ({})", human(total))
    } else {
        what
    }
}

fn total_size(paths: &[PathBuf]) -> u64 {
    let mut total = 0u64;
    let mut seen = 0usize;
    let mut stack: Vec<PathBuf> = paths.to_vec();
    while let Some(p) = stack.pop() {
        seen += 1;
        if seen > SIZE_SCAN_LIMIT {
            return 0;
        }
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        } else if let Ok(m) = std::fs::metadata(&p)
            && m.is_file()
        {
            total += m.len();
        }
    }
    total
}

// ------------------------------------------------------------------------- lista (envio)

/// A lista de tudo o que vai (pastas por inteiro) e, para cada arquivo, onde ele está.
fn build_manifest(paths: &[PathBuf]) -> (Vec<Entry>, Vec<Option<PathBuf>>) {
    let mut entries = Vec::new();
    let mut sources = Vec::new();
    for top in paths {
        let Some(name) = top.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        walk(top, &name, &mut entries, &mut sources);
    }
    (entries, sources)
}

fn walk(path: &Path, rel: &str, entries: &mut Vec<Entry>, sources: &mut Vec<Option<PathBuf>>) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        warn!(path = %path.display(), "não deu para ler; fica de fora");
        return;
    };
    if meta.is_dir() {
        entries.push(Entry {
            path: rel.to_owned(),
            size: 0,
            dir: true,
        });
        sources.push(None);
        let mut children: Vec<_> = match std::fs::read_dir(path) {
            Ok(rd) => rd.flatten().map(|e| e.path()).collect(),
            Err(err) => {
                warn!(path = %path.display(), %err, "pasta sem leitura; vai vazia");
                return;
            }
        };
        children.sort();
        for child in children {
            let name = child
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            walk(&child, &format!("{rel}/{name}"), entries, sources);
        }
    } else if let Ok(m) = std::fs::metadata(path)
        && m.is_file()
    {
        // Atalho para arquivo vai como o arquivo; para pasta fica de fora (evita voltas).
        entries.push(Entry {
            path: rel.to_owned(),
            size: m.len(),
            dir: false,
        });
        sources.push(Some(path.to_owned()));
    }
}

// ------------------------------------------------------------------- nomes (recebimento)

/// Um pedaço de caminho seguro para gravar aqui. `None` se for perigoso (`..`, vazio).
fn clean_component(c: &str) -> Option<String> {
    if c.is_empty() || c == "." || c == ".." {
        return None;
    }
    let bad = |ch: char| {
        ch.is_control() || matches!(ch, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
    };
    let mut s: String = c.chars().map(|ch| if bad(ch) { '_' } else { ch }).collect();
    // Windows não aceita nome terminado em ponto ou espaço, nem os nomes reservados.
    s = s.trim_end_matches([' ', '.']).to_owned();
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        s.insert(0, '_');
    }
    (!s.is_empty() && s != "." && s != "..").then_some(s)
}

/// Caminho relativo seguro (só partes normais), ou erro.
fn clean_relative(path: &str) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.split('/') {
        let c =
            clean_component(part).with_context(|| format!("nome perigoso na lista: {path:?}"))?;
        out.push(c);
    }
    anyhow::ensure!(
        out.components().all(|c| matches!(c, Component::Normal(_))),
        "nome perigoso na lista: {path:?}"
    );
    Ok(out)
}

/// `nome (1).ext` se `nome.ext` já existir na pasta.
fn unique_name(dest: &Path, name: &str) -> String {
    let free = |n: &str| !dest.join(n).exists() && !dest.join(format!("{n}.{PARTIAL}")).exists();
    if free(name) {
        return name.to_owned();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (1..)
        .map(|n| format!("{stem} ({n}){ext}"))
        .find(|n| free(n))
        .unwrap()
}

/// O que já foi recebido, para retomar numa conexão nova.
pub struct Receiver {
    dest: PathBuf,
    entries: Vec<Entry>,
    targets: Vec<PathBuf>,
    next: u32,
    offset: u64,
}

impl Receiver {
    pub fn new(dest: PathBuf) -> Self {
        Self {
            dest,
            entries: Vec::new(),
            targets: Vec::new(),
            next: 0,
            offset: 0,
        }
    }

    pub fn dest(&self) -> &Path {
        &self.dest
    }

    /// Prepara a lista: nomes seguros, sem sobrescrever nada, pastas criadas.
    fn plan(&mut self, entries: Vec<Entry>) -> Result<()> {
        if !self.entries.is_empty() {
            if self.entries != entries {
                return Err(
                    Stop("os arquivos mudaram no outro computador durante a cópia".into()).into(),
                );
            }
            return Ok(());
        }
        let mut renamed: std::collections::HashMap<String, String> = Default::default();
        let mut targets = Vec::with_capacity(entries.len());
        for e in &entries {
            let rel = clean_relative(&e.path).map_err(|e| Stop(format!("{e:#}")))?;
            let mut parts = rel.iter().map(|p| p.to_string_lossy().into_owned());
            let top = parts.next().context("nome vazio na lista")?;
            let top = renamed
                .entry(top.clone())
                .or_insert_with(|| unique_name(&self.dest, &top))
                .clone();
            let mut target = self.dest.join(top);
            for p in parts {
                target.push(p);
            }
            if e.dir {
                std::fs::create_dir_all(&target)
                    .with_context(|| format!("não deu para criar {}", target.display()))?;
            } else if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("não deu para criar {}", parent.display()))?;
            }
            targets.push(target);
        }
        let first = targets
            .iter()
            .zip(&entries)
            .find(|(t, _)| t.parent() == Some(self.dest.as_path()))
            .map(|(t, _)| t.display().to_string());
        self.entries = entries;
        self.targets = targets;
        let files_total = self.entries.iter().filter(|e| !e.dir).count() as u32;
        let total = self.entries.iter().map(|e| e.size).sum();
        update(|v| {
            v.files_total = files_total;
            v.total = total;
            v.first = first;
        });
        Ok(())
    }

    fn partial(&self, i: usize) -> PathBuf {
        let t = &self.targets[i];
        let mut name = t.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{PARTIAL}"));
        t.with_file_name(name)
    }

    /// Apaga o arquivo pela metade (depois de cancelar ou desistir).
    pub fn discard_partial(&self) {
        if (self.next as usize) < self.targets.len() {
            let _ = std::fs::remove_file(self.partial(self.next as usize));
        }
    }

    #[cfg(test)]
    fn complete(&self) -> bool {
        !self.entries.is_empty() && self.next as usize >= self.entries.len()
    }
}

// --------------------------------------------------------------------------- transferência

/// Envia a lista e atende o pedido do outro lado.
pub async fn send<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    paths: Vec<PathBuf>,
) -> Result<()> {
    let (entries, sources) = tokio::task::spawn_blocking(move || build_manifest(&paths)).await?;
    if entries.is_empty() {
        let _ = write_data(stream, &Data::Error("nada para enviar".into())).await;
        return Err(Stop("nada para enviar (os arquivos sumiram?)".into()).into());
    }
    let files_total = entries.iter().filter(|e| !e.dir).count() as u32;
    let total: u64 = entries.iter().map(|e| e.size).sum();
    update(|v| {
        v.files_total = files_total;
        v.total = total;
    });
    write_data(stream, &Data::Manifest(entries.clone())).await?;

    let Data::Get { index, offset } = read_data(stream).await? else {
        bail!("pedido inesperado na conexão de dados");
    };
    let start = index as usize;
    let before: u64 = entries[..start.min(entries.len())]
        .iter()
        .map(|e| e.size)
        .sum();
    let files_before = entries[..start.min(entries.len())]
        .iter()
        .filter(|e| !e.dir)
        .count() as u32;
    update(|v| {
        v.done = before + offset;
        v.files_done = files_before;
    });
    for i in start..entries.len() {
        let (Some(src), entry) = (&sources[i], &entries[i]) else {
            continue;
        };
        let skip = if i == start { offset } else { 0 };
        let name = entry.path.clone();
        update(|v| v.current = name);
        send_file(stream, src, entry.size, skip).await?;
        update(|v| v.files_done += 1);
    }
    write_data(stream, &Data::Done).await?;
    match read_data(stream).await? {
        Data::Done => Ok(()),
        _ => bail!("o outro computador não confirmou"),
    }
}

async fn send_file<S: AsyncWrite + Unpin>(
    stream: &mut S,
    src: &Path,
    size: u64,
    skip: u64,
) -> Result<()> {
    let mut file = tokio::fs::File::open(src)
        .await
        .with_context(|| format!("não deu para abrir {}", src.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    // O SHA-256 é do arquivo inteiro: o começo já enviado passa só pelo hash.
    let mut left_skip = skip;
    while left_skip > 0 {
        let n = file.read(&mut buf[..CHUNK.min(left_skip as usize)]).await?;
        anyhow::ensure!(n > 0, "{} encolheu durante a cópia", src.display());
        hasher.update(&buf[..n]);
        left_skip -= n as u64;
    }
    let mut left = size - skip;
    while left > 0 {
        if cancelled() {
            let _ = write_data(stream, &Data::Error("cancelado".into())).await;
            bail!("cancelado");
        }
        let n = file.read(&mut buf[..CHUNK.min(left as usize)]).await?;
        anyhow::ensure!(n > 0, "{} encolheu durante a cópia", src.display());
        hasher.update(&buf[..n]);
        write_data(stream, &Data::Chunk(buf[..n].to_vec())).await?;
        left -= n as u64;
        update(|v| v.done += n as u64);
    }
    write_data(stream, &Data::FileEnd(hasher.finalize().into())).await
}

/// Recebe (ou continua recebendo) numa conexão de dados.
pub async fn receive<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    rx: &mut Receiver,
) -> Result<()> {
    let Data::Manifest(entries) = read_data(stream).await? else {
        bail!("a conexão de dados não começou pela lista");
    };
    anyhow::ensure!(!entries.is_empty(), "lista vazia");
    rx.plan(entries)?;
    // Pula pastas e arquivos vazios já feitos.
    write_data(
        stream,
        &Data::Get {
            index: rx.next,
            offset: rx.offset,
        },
    )
    .await?;
    let before: u64 = rx.entries[..rx.next as usize].iter().map(|e| e.size).sum();
    let files_before = rx.entries[..rx.next as usize]
        .iter()
        .filter(|e| !e.dir)
        .count() as u32;
    update(|v| {
        v.done = before + rx.offset;
        v.files_done = files_before;
    });

    while (rx.next as usize) < rx.entries.len() {
        let i = rx.next as usize;
        if rx.entries[i].dir {
            rx.next += 1;
            continue;
        }
        let name = rx.entries[i].path.clone();
        update(|v| v.current = name);
        receive_file(stream, rx, i).await?;
        rx.next += 1;
        rx.offset = 0;
        update(|v| v.files_done += 1);
    }
    match read_data(stream).await? {
        Data::Done => {}
        _ => bail!("o outro computador mandou mais do que a lista"),
    }
    write_data(stream, &Data::Done).await?;
    Ok(())
}

async fn receive_file<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    rx: &mut Receiver,
    i: usize,
) -> Result<()> {
    let partial = rx.partial(i);
    let size = rx.entries[i].size;
    let mut hasher = Sha256::new();
    let mut file = if rx.offset > 0 {
        // Retomando: o que já chegou entra no hash.
        let mut f = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&partial)
            .await?;
        let mut buf = vec![0u8; CHUNK];
        let mut left = rx.offset;
        while left > 0 {
            let n = f.read(&mut buf[..CHUNK.min(left as usize)]).await?;
            anyhow::ensure!(n > 0, "o arquivo parcial encolheu");
            hasher.update(&buf[..n]);
            left -= n as u64;
        }
        f.seek(std::io::SeekFrom::Start(rx.offset)).await?;
        f.set_len(rx.offset).await?;
        f
    } else {
        tokio::fs::File::create(&partial)
            .await
            .with_context(|| format!("não deu para criar {}", partial.display()))?
    };
    let mut got = rx.offset;
    loop {
        if cancelled() {
            let _ = write_data(stream, &Data::Error("cancelado".into())).await;
            bail!("cancelado");
        }
        match read_data(stream).await? {
            Data::Chunk(bytes) => {
                anyhow::ensure!(
                    got + bytes.len() as u64 <= size,
                    "chegou mais do que o tamanho do arquivo"
                );
                hasher.update(&bytes);
                file.write_all(&bytes).await?;
                got += bytes.len() as u64;
                rx.offset = got;
                update(|v| v.done += bytes.len() as u64);
            }
            Data::FileEnd(sha) => {
                file.flush().await?;
                drop(file);
                anyhow::ensure!(got == size, "o arquivo chegou incompleto");
                if <[u8; 32]>::from(hasher.finalize()) != sha {
                    let _ = tokio::fs::remove_file(&partial).await;
                    rx.offset = 0;
                    bail!(
                        "o conteúdo de {} chegou diferente; vai de novo",
                        rx.entries[i].path
                    );
                }
                tokio::fs::rename(&partial, &rx.targets[i]).await?;
                return Ok(());
            }
            other => bail!("mensagem inesperada no meio do arquivo: {other:?}"),
        }
    }
}

/// Tentativas para uma cópia (a conexão de dados pode cair; o recebimento continua de onde
/// parou).
pub const ATTEMPTS: u32 = 5;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // o cliente roda no Linux
const RETRY_AFTER: Duration = Duration::from_secs(2);

// -------------------------------------------------------------- fluxos: quem abre a conexão

/// Cliente: busca a oferta `id` do servidor (Ctrl+V aqui ou "Enviar" lá). `open(client_sends)`
/// abre uma conexão de dados.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // o cliente roda no Linux
pub async fn fetch<S, F, Fut>(id: u64, open: F)
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: Fn(bool) -> Fut,
    Fut: std::future::Future<Output = Result<S>>,
{
    let Some(offer) = remote_offer(id) else {
        warn!("arquivos: a oferta {id} não é a atual");
        return;
    };
    if is_running() {
        warn!("já há uma cópia de arquivos em andamento");
        return;
    }
    let Some(dest) = destination(&offer.names, offer.total, &peer_name(offer.from)).await else {
        return;
    };
    begin(false, Some(&dest));
    let mut rx = Receiver::new(dest.clone());
    let mut result = Err(anyhow::anyhow!("sem tentativa"));
    for attempt in 1..=ATTEMPTS {
        result = match open(false).await {
            Ok(mut s) => receive(&mut s, &mut rx).await,
            Err(e) => Err(e),
        };
        match &result {
            Ok(()) => break,
            Err(e) if retryable(e) && attempt < ATTEMPTS => {
                info!("cópia interrompida ({e:#}); retomando ({attempt}/{ATTEMPTS})");
                update(|v| v.current = "reconectando…".into());
                tokio::time::sleep(RETRY_AFTER).await;
            }
            Err(_) => break,
        }
    }
    if result.is_err() {
        rx.discard_partial();
    }
    report(&result, Some(&dest));
}

/// Cliente: manda ao servidor a oferta local `id` (o servidor pediu com `Pull`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // o cliente roda no Linux
pub async fn push<S, F, Fut>(id: u64, open: F)
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: Fn(bool) -> Fut,
    Fut: std::future::Future<Output = Result<S>>,
{
    let Some(paths) = local_paths(id, false) else {
        warn!("arquivos: o servidor pediu a oferta {id}, que não é a atual");
        return;
    };
    begin(true, None);
    let mut result = Err(anyhow::anyhow!("sem tentativa"));
    for attempt in 1..=ATTEMPTS {
        result = match open(true).await {
            Ok(mut s) => send(&mut s, paths.clone()).await,
            Err(e) => Err(e),
        };
        match &result {
            Ok(()) => break,
            Err(e) if retryable(e) && attempt < ATTEMPTS => {
                info!("envio interrompido ({e:#}); retomando ({attempt}/{ATTEMPTS})");
                tokio::time::sleep(RETRY_AFTER).await;
            }
            Err(_) => break,
        }
    }
    report(&result, None);
}

/// Servidor: o recebimento em andamento, esperando a conexão de dados do cliente.
struct Pending {
    id: u64,
    rx: Receiver,
    failures: u32,
    generation: u64,
}

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Servidor: traz para cá a oferta `id` do cliente (Ctrl+V no Windows ou "Enviar" no cliente).
pub async fn receive_here(id: u64) {
    let Some(offer) = remote_offer(id) else {
        warn!("arquivos: a oferta {id} não é a atual");
        return;
    };
    if is_running() {
        warn!("já há uma cópia de arquivos em andamento");
        return;
    }
    let Some(dest) = destination(&offer.names, offer.total, &peer_name(offer.from)).await else {
        return;
    };
    begin(false, Some(&dest));
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    *PENDING.lock().unwrap() = Some(Pending {
        id,
        rx: Receiver::new(dest),
        failures: 0,
        generation,
    });
    send_msg(Some(offer.from), Msg::Pull { id });
    watchdog(generation);
}

/// Sem conexão do cliente em 30 s, o recebimento é dado como perdido.
fn watchdog(generation: u64) {
    spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        let lost = {
            let mut p = PENDING.lock().unwrap();
            if p.as_ref().is_some_and(|p| p.generation == generation) {
                p.take()
            } else {
                None
            }
        };
        if let Some(p) = lost {
            p.rx.discard_partial();
            report(
                &Err(anyhow::anyhow!("o outro computador não mandou os arquivos")),
                Some(p.rx.dest()),
            );
        }
    });
}

/// Servidor: uma conexão de dados do cliente (`DataOpen`).
pub async fn serve_data<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    offer: u64,
    client_sends: bool,
) -> Result<()> {
    if client_sends {
        let taken = {
            let mut p = PENDING.lock().unwrap();
            if p.as_ref().is_some_and(|p| p.id == offer) {
                p.take()
            } else {
                None
            }
        };
        let Some(mut p) = taken else {
            let _ = write_data(stream, &Data::Error("a cópia foi cancelada aqui".into())).await;
            bail!("conexão de dados sem recebimento esperando");
        };
        let result = receive(stream, &mut p.rx).await;
        match &result {
            Ok(()) => report(&result, Some(p.rx.dest())),
            Err(e) if retryable(e) && p.failures + 1 < ATTEMPTS => {
                // O cliente tenta de novo; o recebimento continua de onde parou.
                p.failures += 1;
                p.generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
                update(|v| v.current = "reconectando…".into());
                let generation = p.generation;
                *PENDING.lock().unwrap() = Some(p);
                watchdog(generation);
            }
            Err(_) => {
                p.rx.discard_partial();
                report(&result, Some(p.rx.dest()));
            }
        }
        result
    } else {
        let Some(paths) = local_paths(offer, true) else {
            let _ = write_data(
                stream,
                &Data::Error("esses arquivos não estão mais copiados".into()),
            )
            .await;
            bail!("pedido de arquivos que não estão oferecidos");
        };
        begin(true, None);
        let result = send(stream, paths).await;
        finish(&result);
        if result.is_ok() {
            report(&result, None);
        }
        result
    }
}

/// Os comandos de arquivos da janela (iguais no servidor e no cliente). `false` se não for um.
pub fn handle(cmd: &crate::ipc::Cmd) -> bool {
    use crate::ipc::Cmd;
    match cmd {
        Cmd::SendFiles => spawn(pick_and_send()),
        Cmd::SendPaths(paths) => {
            let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
            spawn(async move {
                let _ = tokio::task::spawn_blocking(move || send_paths(paths)).await;
            });
        }
        Cmd::CancelTransfer => cancel(),
        Cmd::SetSaveDir(dir) => set_fixed_dir(dir.as_ref().map(PathBuf::from)),
        Cmd::ChooseSaveDir => spawn(async {
            if let Ok(Some((dir, _))) =
                dialog::pick_folder("Pasta para os arquivos recebidos", &default_dir()).await
            {
                set_fixed_dir(Some(dir));
            }
        }),
        _ => return false,
    }
    true
}

/// O que a janela mostra sobre arquivos.
pub fn ipc_view() -> crate::ipc::FilesView {
    crate::ipc::FilesView {
        available: peer_supports(),
        transfer: view(),
        save_dir: fixed_dir().map(|d| d.display().to_string()),
    }
}

/// O resultado no log e, no Linux, numa notificação; no Windows, a pasta aberta.
pub fn report(result: &Result<()>, receiving: Option<&Path>) {
    finish(result);
    let v = view();
    match result {
        Ok(()) => {
            let (files, total) = v.as_ref().map_or((0, 0), |v| (v.files_total, v.total));
            let what = format!(
                "{files} arquivo{} ({})",
                if files == 1 { "" } else { "s" },
                human(total)
            );
            match receiving {
                Some(dest) => {
                    info!(dest = %dest.display(), "{what} recebidos");
                    notify_done(&format!("{what} recebidos"), dest, v.and_then(|v| v.first));
                }
                None => info!("{what} enviados"),
            }
        }
        Err(_) if cancelled() => info!("cópia cancelada"),
        Err(err) => {
            warn!("a cópia de arquivos falhou: {err:#}");
            if receiving.is_some() {
                notify_error(&format!("{err:#}"));
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn notify_done(title: &str, dest: &Path, _first: Option<String>) {
    crate::linux::client::notify(
        &format!("Crab: {title}"),
        &format!("Salvos em {}", dest.display()),
    );
}

#[cfg(target_os = "linux")]
fn notify_error(err: &str) {
    crate::linux::client::notify("Crab: a cópia de arquivos falhou", err);
}

#[cfg(windows)]
fn notify_done(_title: &str, dest: &Path, first: Option<String>) {
    open_folder(dest, first.as_deref().map(Path::new));
}

#[cfg(windows)]
fn notify_error(err: &str) {
    let text = format!("A cópia de arquivos falhou:\n\n{err}");
    std::thread::spawn(move || dialog::message("Crab", &text));
}

#[cfg(not(any(windows, target_os = "linux")))]
fn notify_done(_: &str, _: &Path, _: Option<String>) {}
#[cfg(not(any(windows, target_os = "linux")))]
fn notify_error(_: &str) {}

/// Abre a pasta (com o item selecionado, no Windows).
pub fn open_folder(dest: &Path, select: Option<&Path>) {
    #[cfg(windows)]
    let r = match select {
        Some(item) => std::process::Command::new("explorer")
            .arg(format!("/select,{}", item.display()))
            .spawn(),
        None => std::process::Command::new("explorer").arg(dest).spawn(),
    };
    #[cfg(not(windows))]
    let r = {
        let _ = select;
        std::process::Command::new("xdg-open").arg(dest).spawn()
    };
    if let Err(err) = r {
        debug!(%err, "não deu para abrir a pasta");
    }
}

// ------------------------------------------------------------------ onde salvar (pergunta)

/// A pasta fixa ("usar sempre esta pasta"), se houver e existir.
pub fn fixed_dir() -> Option<PathBuf> {
    let dir = crate::config::Config::load().ok()?.files.save_dir?;
    let dir = PathBuf::from(dir);
    dir.is_dir().then_some(dir)
}

pub fn set_fixed_dir(dir: Option<PathBuf>) {
    crate::config::update(|c| c.files.save_dir = dir.map(|d| d.display().to_string()));
    match fixed_dir() {
        Some(d) => info!(dir = %d.display(), "arquivos recebidos vão sempre para esta pasta"),
        None => info!("o Crab vai perguntar onde salvar os arquivos recebidos"),
    }
}

pub fn default_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Onde salvar: a pasta fixa ou a pergunta. `None` se o usuário cancelou.
pub async fn destination(names: &[String], total: u64, peer: &str) -> Option<PathBuf> {
    if let Some(dir) = fixed_dir() {
        return Some(dir);
    }
    let title = format!("Salvar {} de {peer}", describe(names, total));
    match dialog::pick_folder(&title, &default_dir()).await {
        Ok(Some((dir, always))) => {
            if always {
                set_fixed_dir(Some(dir.clone()));
            }
            Some(dir)
        }
        Ok(None) => {
            info!("onde salvar: cancelado");
            None
        }
        Err(err) => {
            warn!("não deu para perguntar onde salvar: {err:#}");
            None
        }
    }
}

/// "Enviar arquivos…": o seletor de arquivos deste computador.
pub async fn pick_and_send() {
    if !peer_supports() {
        warn!(
            "para enviar arquivos, conecte os dois computadores (com o Crab atualizado nos dois)"
        );
        return;
    }
    match dialog::pick_files("Enviar arquivos pelo Crab").await {
        Ok(paths) if !paths.is_empty() => {
            tokio::task::spawn_blocking(move || send_paths(paths));
        }
        Ok(_) => {}
        Err(err) => warn!("não deu para escolher os arquivos: {err:#}"),
    }
}

#[cfg(target_os = "linux")]
pub mod dialog {
    use std::path::{Path, PathBuf};

    use anyhow::Result;
    use ashpd::desktop::file_chooser::{Choice, SelectedFiles};

    fn to_path(uri: &ashpd::Uri) -> Option<PathBuf> {
        super::parse_uri_list(uri.as_str()).into_iter().next()
    }

    /// A pasta escolhida e se "usar sempre esta pasta" foi marcado.
    pub async fn pick_folder(title: &str, start: &Path) -> Result<Option<(PathBuf, bool)>> {
        let request = SelectedFiles::open_file()
            .title(title)
            .accept_label("Salvar aqui")
            .modal(true)
            .directory(true)
            .multiple(false)
            .current_folder(start)?
            .choice(Choice::boolean("always", "Usar sempre esta pasta", false))
            .send()
            .await?;
        let files = match request.response() {
            Ok(f) => f,
            Err(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) => {
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        let always = files
            .choices()
            .iter()
            .any(|(id, v)| id == "always" && v == "true");
        Ok(files.uris().first().and_then(to_path).map(|p| (p, always)))
    }

    pub async fn pick_files(title: &str) -> Result<Vec<PathBuf>> {
        let request = SelectedFiles::open_file()
            .title(title)
            .accept_label("Enviar")
            .modal(true)
            .multiple(true)
            .send()
            .await?;
        match request.response() {
            Ok(files) => Ok(files.uris().iter().filter_map(to_path).collect()),
            Err(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(windows)]
pub mod dialog;

#[cfg(not(any(windows, target_os = "linux")))]
pub mod dialog {
    use std::path::{Path, PathBuf};
    pub async fn pick_folder(_: &str, _: &Path) -> anyhow::Result<Option<(PathBuf, bool)>> {
        anyhow::bail!("sem suporte neste sistema")
    }
    pub async fn pick_files(_: &str) -> anyhow::Result<Vec<PathBuf>> {
        anyhow::bail!("sem suporte neste sistema")
    }
}

// ------------------------------------------------------------------------- Linux: clipboard

/// Os arquivos de um `text/uri-list` (só `file://`). Vazio se não houver nenhum.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // o cliente roda no Linux
pub fn parse_uri_list(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("file://"))
        .filter_map(|rest| {
            // file:///caminho ou file://localhost/caminho
            let path = rest.strip_prefix("localhost").unwrap_or(rest);
            path.starts_with('/')
                .then(|| PathBuf::from(percent_decode(path)))
        })
        .collect()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // o cliente roda no Linux
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nomes_perigosos_sao_recusados_ou_limpos() {
        assert!(clean_relative("../etc/passwd").is_err());
        assert!(clean_relative("a/../../b").is_err());
        assert!(clean_relative("").is_err());
        assert!(clean_relative("a//b").is_err());
        assert_eq!(
            clean_relative("pasta/x.txt").unwrap(),
            PathBuf::from("pasta").join("x.txt")
        );
        assert_eq!(clean_component("a:b?.txt").unwrap(), "a_b_.txt");
        assert_eq!(clean_component("CON.txt").unwrap(), "_CON.txt");
        assert_eq!(clean_component("nome. ").unwrap(), "nome");
        assert_eq!(clean_component("C:\\Windows").unwrap(), "C__Windows");
        assert!(clean_component("...").is_none());
    }

    #[test]
    fn le_uri_list() {
        let list = "file:///home/h/Documentos/rel%C3%B3rio%201.pdf\r\n# comentário\r\nhttps://x.com\nfile://localhost/tmp/a\n";
        assert_eq!(
            parse_uri_list(list),
            vec![
                PathBuf::from("/home/h/Documentos/relório 1.pdf"),
                PathBuf::from("/tmp/a")
            ]
        );
        assert!(parse_uri_list("https://exemplo.com").is_empty());
    }

    /// Abre o seletor de pasta de verdade (portal do KDE / Windows). Manual.
    #[tokio::test]
    #[ignore]
    async fn seletor_de_pasta() {
        let r = dialog::pick_folder("Salvar 2 itens (3 MB) de TESTE", &default_dir()).await;
        println!("{r:?}");
    }

    #[test]
    fn tamanhos_legiveis() {
        assert_eq!(human(512), "512 B");
        assert_eq!(human(1536), "1,5 KB");
        assert_eq!(human(120 * 1024 * 1024), "120 MB");
        assert_eq!(describe(&["a.pdf".into()], 0), "\"a.pdf\"");
        assert_eq!(
            describe(&["a".into(), "b".into()], 2048),
            "2 itens (2,0 KB)"
        );
    }

    #[test]
    fn decide_o_ctrl_v() {
        set_peer_supports(true);
        note_text();
        assert_eq!(paste_action(true), Paste::Pass);
        offer_remote(1, 7, vec!["x".into()], 1);
        assert_eq!(paste_action(false), Paste::Receive(7));
        assert_eq!(paste_action(true), Paste::Pass);
        note_text();
        assert_eq!(paste_action(false), Paste::Pass);
    }

    /// Envio e recebimento de verdade, por um duplex na memória, com queda no meio e retomada.
    #[tokio::test]
    async fn copia_pasta_retoma_e_nao_sobrescreve() {
        let base = std::env::temp_dir().join(format!("crab-files-{}", new_id()));
        let src = base.join("origem");
        let dest = base.join("destino");
        std::fs::create_dir_all(src.join("pasta/sub")).unwrap();
        std::fs::create_dir_all(src.join("pasta/vazia")).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        let big: Vec<u8> = (0..(3 * CHUNK + 1234))
            .map(|i| (i * 7 % 251) as u8)
            .collect();
        std::fs::write(src.join("pasta/sub/grande.bin"), &big).unwrap();
        std::fs::write(src.join("pasta/a.txt"), b"ola").unwrap();
        std::fs::write(src.join("solto.txt"), b"x").unwrap();
        // Já existe um "solto.txt" no destino: o novo vira "solto (1).txt".
        std::fs::write(dest.join("solto.txt"), b"antigo").unwrap();
        let paths = vec![src.join("pasta"), src.join("solto.txt")];

        begin(false, Some(&dest));
        let mut rx = Receiver::new(dest.clone());

        // 1ª conexão: cai depois de uns pedaços.
        {
            let (mut a, mut b) = tokio::io::duplex(64 * 1024);
            let p = paths.clone();
            let sender = tokio::spawn(async move { send(&mut a, p).await });
            let r = tokio::time::timeout(Duration::from_secs(10), async {
                let Data::Manifest(e) = read_data(&mut b).await.unwrap() else {
                    panic!()
                };
                rx.plan(e).unwrap();
                write_data(
                    &mut b,
                    &Data::Get {
                        index: 0,
                        offset: 0,
                    },
                )
                .await
                .unwrap();
                // pasta, a.txt, sub, grande.bin: recebe a.txt e um pedaço do grande.
                rx.next = 1;
                receive_file(&mut b, &mut rx, 1).await.unwrap();
                rx.next = 2;
                rx.next = 3;
                let partial = rx.partial(3);
                let mut f = tokio::fs::File::create(&partial).await.unwrap();
                let Data::Chunk(c) = read_data(&mut b).await.unwrap() else {
                    panic!()
                };
                f.write_all(&c).await.unwrap();
                rx.offset = c.len() as u64;
            })
            .await;
            assert!(r.is_ok());
            drop(b);
            let _ = sender.await;
        }
        assert_eq!(rx.offset, CHUNK as u64);

        // 2ª conexão: retoma do meio do grande.
        let (mut a, mut b) = tokio::io::duplex(64 * 1024);
        let sender = tokio::spawn(async move { send(&mut a, paths).await });
        receive(&mut b, &mut rx).await.unwrap();
        sender.await.unwrap().unwrap();

        assert!(rx.complete());
        assert_eq!(
            std::fs::read(dest.join("pasta/sub/grande.bin")).unwrap(),
            big
        );
        assert_eq!(std::fs::read(dest.join("pasta/a.txt")).unwrap(), b"ola");
        assert!(dest.join("pasta/vazia").is_dir());
        assert_eq!(std::fs::read(dest.join("solto.txt")).unwrap(), b"antigo");
        assert_eq!(std::fs::read(dest.join("solto (1).txt")).unwrap(), b"x");
        assert!(
            !dest
                .join(format!("pasta/sub/grande.bin.{PARTIAL}"))
                .exists()
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}

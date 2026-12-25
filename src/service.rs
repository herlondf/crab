//! O lado do serviço no canal local: atende a janela (`crab gui`).

use std::{sync::Arc, time::Duration};

use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::{
    brand::Status,
    ipc::{Cmd, Event, Listener, State},
    logbuf,
    proto::{read_frame, write_frame},
};

/// O servidor ou o cliente, visto pela janela.
pub trait Backend: Send + Sync + 'static {
    fn state(&self) -> State;
    fn handle(&self, cmd: Cmd);
}

/// Atende a janela enquanto o processo viver. Sem canal (outro serviço já atende), só avisa.
/// Aviso de "vou sair" para todas as janelas conectadas.
static CLOSING: std::sync::OnceLock<tokio::sync::broadcast::Sender<()>> =
    std::sync::OnceLock::new();

fn closing() -> &'static tokio::sync::broadcast::Sender<()> {
    CLOSING.get_or_init(|| tokio::sync::broadcast::channel(4).0)
}

pub fn spawn(backend: Arc<dyn Backend>, status: watch::Receiver<Status>) {
    tokio::spawn(async move {
        let mut listener = match Listener::bind().await {
            Ok(Some(l)) => l,
            Ok(None) => {
                warn!("outro Crab já atende a janela; esta instância fica sem ela");
                return;
            }
            Err(err) => {
                warn!("sem canal para a janela: {err:#}");
                return;
            }
        };
        loop {
            match listener.accept().await {
                Ok(stream) => {
                    debug!("janela conectada");
                    tokio::spawn(session(stream, backend.clone(), status.clone()));
                }
                Err(err) => {
                    warn!("canal da janela: {err:#}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    });
}

async fn session(
    stream: Box<dyn crate::ipc::Stream>,
    backend: Arc<dyn Backend>,
    mut status: watch::Receiver<Status>,
) {
    let (mut rd, mut wr) = tokio::io::split(stream);
    let (lines, mut logs) = logbuf::get().snapshot_and_subscribe();
    let mut last = backend.state();
    if write_frame(&mut wr, &Event::State(Box::new(last.clone())))
        .await
        .is_err()
        || write_frame(&mut wr, &Event::Log(lines)).await.is_err()
    {
        return;
    }

    // Leitura numa task: `read_frame` não pode ser cancelado no meio.
    let (cmd_tx, mut cmds) = tokio::sync::mpsc::unbounded_channel::<Cmd>();
    let reader = tokio::spawn(async move {
        while let Ok(Some(cmd)) = read_frame::<_, Cmd>(&mut rd).await {
            if cmd_tx.send(cmd).is_err() {
                break;
            }
        }
    });

    let mut tick = tokio::time::interval(Duration::from_millis(500));
    let mut closing_rx = closing().subscribe();
    // A janela da tela pede os quadros com `WatchScreen`.
    let mut frames: Option<watch::Receiver<Option<crate::screen::FrameEvent>>> = None;
    loop {
        let mut send_state = false;
        tokio::select! {
            cmd = cmds.recv() => match cmd {
                Some(Cmd::Quit) => {
                    // Fecha as janelas antes de sair (elas seguram o crab.exe no Windows).
                    info!("saindo a pedido da janela ou do `crab stop`");
                    let _ = closing().send(());
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    backend.handle(Cmd::Quit);
                }
                Some(Cmd::WatchScreen) => {
                    frames = Some(crate::screen::subscribe());
                }
                Some(cmd) => {
                    info!(?cmd, "comando da janela");
                    backend.handle(cmd);
                    send_state = true;
                }
                None => break,
            },
            _ = closing_rx.recv() => {
                let _ = write_frame(&mut wr, &Event::Closing).await;
                break;
            }
            changed = status.changed() => {
                if changed.is_err() { break; }
                send_state = true;
            }
            _ = tick.tick() => send_state = true,
            Some(jpeg) = async {
                match frames.as_mut() {
                    Some(rx) => match rx.changed().await {
                        Ok(()) => rx.borrow_and_update().as_ref().map(|f| f.jpeg.clone()),
                        Err(_) => std::future::pending().await,
                    },
                    None => std::future::pending().await,
                }
            } => {
                if write_frame(&mut wr, &Event::Frame(jpeg.to_vec())).await.is_err() {
                    break;
                }
                send_state = true;
            }
            line = logs.recv() => {
                let mut batch = match line {
                    Ok(l) => vec![l],
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => Vec::new(),
                    Err(_) => break,
                };
                while let Ok(l) = logs.try_recv() {
                    batch.push(l);
                }
                if !batch.is_empty() && write_frame(&mut wr, &Event::Log(batch)).await.is_err() {
                    break;
                }
            }
        }
        if send_state {
            let now = backend.state();
            if now != last {
                if write_frame(&mut wr, &Event::State(Box::new(now.clone())))
                    .await
                    .is_err()
                {
                    break;
                }
                last = now;
            }
        }
    }
    reader.abort();
    debug!("janela desconectada");
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::{
        config::Side,
        ipc::{self, Role},
    };

    struct Fake(Mutex<Vec<Cmd>>, Mutex<Side>);

    impl Backend for Fake {
        fn state(&self) -> State {
            State {
                role: Role::Server,
                version: "t".into(),
                name: "teste".into(),
                status: Status::Waiting { addr: "x".into() },
                address: "x".into(),
                interface: String::new(),
                local_screen: None,
                peer_screen: None,
                side: *self.1.lock().unwrap(),
                switch_key: "ScrollLock".into(),
                peers: Vec::new(),
                paused: false,
                autostart: None,
                latency_ms: None,
                net: None,
                files: None,
                share_screen: None,
                share_audio: None,
                screen: None,
                elevated: None,
                update_available: None,
                update_status: None,
                update_note: None,
                server_layout: None,
                focus_here: None,
                server_audio: None,
                mouse_udp: None,
            }
        }

        fn handle(&self, cmd: Cmd) {
            if let Cmd::SetSide(s) = &cmd {
                *self.1.lock().unwrap() = *s;
            }
            self.0.lock().unwrap().push(cmd);
        }
    }

    #[tokio::test]
    async fn janela_manda_comando_e_recebe_o_estado_novo() {
        let dir = std::env::temp_dir().join(format!("crab-ipc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // SAFETY: só este teste usa o canal; nenhum outro lê XDG_RUNTIME_DIR ao mesmo tempo.
        unsafe { std::env::set_var("XDG_RUNTIME_DIR", &dir) };

        let fake = Arc::new(Fake(Mutex::default(), Mutex::new(Side::Right)));
        let (_status_tx, status_rx) = watch::channel(Status::Starting);
        spawn(fake.clone(), status_rx);

        let mut stream = None;
        for _ in 0..50 {
            if let Ok(s) = ipc::connect().await {
                stream = Some(s);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (mut rd, mut wr) = tokio::io::split(stream.expect("o canal não abriu"));

        let first: Option<Event> = read_frame(&mut rd).await.unwrap();
        assert!(matches!(first, Some(Event::State(s)) if s.side == Side::Right));

        write_frame(&mut wr, &Cmd::SetSide(Side::Left))
            .await
            .unwrap();
        // Chega o log inicial e depois o estado novo.
        let mut got_left = false;
        for _ in 0..10 {
            match tokio::time::timeout(Duration::from_secs(2), read_frame::<_, Event>(&mut rd))
                .await
            {
                Ok(Ok(Some(Event::State(s)))) if s.side == Side::Left => {
                    got_left = true;
                    break;
                }
                Ok(Ok(Some(_))) => continue,
                _ => break,
            }
        }
        assert!(got_left, "o estado com o lado novo não chegou");
        assert_eq!(
            fake.0.lock().unwrap().as_slice(),
            &[Cmd::SetSide(Side::Left)]
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}

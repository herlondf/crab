//! As últimas linhas do log, em memória, para a janela mostrar ao vivo.

use std::{
    collections::VecDeque,
    io::Write,
    sync::{Mutex, OnceLock},
};

use tokio::sync::broadcast;

const KEEP: usize = 1000;

pub struct LogBuffer {
    lines: Mutex<VecDeque<String>>,
    tx: broadcast::Sender<String>,
}

static LOG: OnceLock<LogBuffer> = OnceLock::new();

/// O buffer do processo (criado na primeira chamada).
pub fn get() -> &'static LogBuffer {
    LOG.get_or_init(|| LogBuffer {
        lines: Mutex::new(VecDeque::with_capacity(KEEP)),
        tx: broadcast::channel(512).0,
    })
}

impl LogBuffer {
    fn push(&self, line: String) {
        let mut lines = self.lines.lock().unwrap();
        if lines.len() == KEEP {
            lines.pop_front();
        }
        lines.push_back(line.clone());
        drop(lines);
        let _ = self.tx.send(line);
    }

    /// As linhas guardadas e a inscrição para as próximas, sem perder nenhuma no meio.
    pub fn snapshot_and_subscribe(&self) -> (Vec<String>, broadcast::Receiver<String>) {
        let lines = self.lines.lock().unwrap();
        let rx = self.tx.subscribe();
        (lines.iter().cloned().collect(), rx)
    }
}

/// Escritor do `tracing_subscriber`: junta o evento e guarda cada linha ao terminar.
pub struct Writer(Vec<u8>);

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let text = String::from_utf8_lossy(&self.0);
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            get().push(line.to_owned());
        }
    }
}

pub struct MakeWriter;

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for MakeWriter {
    type Writer = Writer;

    fn make_writer(&'a self) -> Self::Writer {
        Writer(Vec::with_capacity(160))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guarda_as_linhas_e_avisa() {
        let (_, mut rx) = get().snapshot_and_subscribe();
        {
            let mut w = Writer(Vec::new());
            w.write_all(b"primeira\nsegunda\n").unwrap();
        }
        assert_eq!(rx.try_recv().unwrap(), "primeira");
        assert_eq!(rx.try_recv().unwrap(), "segunda");
        let (lines, _) = get().snapshot_and_subscribe();
        assert!(lines.ends_with(&["primeira".to_owned(), "segunda".to_owned()]));
    }
}

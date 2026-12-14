//! Qualidade da rede entre os dois computadores: histórico da última hora e o teste de 30 s.
//!
//! As medidas vêm do ping do próprio Crab (ida e volta pela mesma conexão do teclado e do
//! mouse). No teste, o ping passa de um a cada 2 s para um a cada 50 ms, sem mudar o
//! protocolo (funciona com qualquer versão do outro lado).

use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

/// Acima disso uma medida conta como pico (o mouse dá uma travada visível).
pub const SPIKE_MS: f32 = 50.0;
const HISTORY: Duration = Duration::from_secs(60 * 60);
pub const TEST_LENGTH: Duration = Duration::from_secs(30);
/// Intervalo do ping durante o teste.
pub const TEST_PING_EVERY: Duration = Duration::from_millis(50);

/// Resultado de um conjunto de medidas, para a janela.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub samples: u32,
    pub avg_ms: f32,
    /// 95% das medidas ficaram abaixo disso.
    pub p95_ms: f32,
    pub max_ms: f32,
    /// Medidas acima de [`SPIKE_MS`].
    pub spikes: u32,
}

impl Summary {
    pub fn of(ms: &[f32]) -> Self {
        if ms.is_empty() {
            return Self::default();
        }
        let mut sorted = ms.to_vec();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let p95 = sorted[((sorted.len() as f32 * 0.95) as usize).min(sorted.len() - 1)];
        Self {
            samples: ms.len() as u32,
            avg_ms: ms.iter().sum::<f32>() / ms.len() as f32,
            p95_ms: p95,
            max_ms: *sorted.last().unwrap(),
            spikes: ms.iter().filter(|&&v| v > SPIKE_MS).count() as u32,
        }
    }
}

/// O teste de 30 s, como a janela vê.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TestView {
    /// Em andamento: 0.0 a 1.0.
    Running(f32),
    Done(Summary),
}

#[derive(Default)]
struct Inner {
    history: VecDeque<(Instant, f32)>,
    test_started: Option<Instant>,
    test: Vec<f32>,
    last_result: Option<Summary>,
}

/// Medidas de um lado (servidor ou cliente).
#[derive(Default)]
pub struct NetStats(Mutex<Inner>);

impl NetStats {
    pub fn record(&self, rtt: Duration) {
        let ms = rtt.as_secs_f32() * 1000.0;
        let now = Instant::now();
        let mut i = self.0.lock().unwrap();
        i.history.push_back((now, ms));
        while i
            .history
            .front()
            .is_some_and(|(t, _)| now.duration_since(*t) > HISTORY)
        {
            i.history.pop_front();
        }
        if i.test_started.is_some() {
            i.test.push(ms);
        }
    }

    /// A última hora.
    pub fn hour(&self) -> Summary {
        let i = self.0.lock().unwrap();
        let ms: Vec<f32> = i.history.iter().map(|(_, v)| *v).collect();
        Summary::of(&ms)
    }

    pub fn start_test(&self) {
        let mut i = self.0.lock().unwrap();
        i.test_started = Some(Instant::now());
        i.test.clear();
    }

    /// O teste está rodando? (Termina sozinho depois de [`TEST_LENGTH`].)
    pub fn testing(&self) -> bool {
        let mut i = self.0.lock().unwrap();
        match i.test_started {
            Some(t) if t.elapsed() >= TEST_LENGTH => {
                let result = Summary::of(&i.test);
                i.last_result = Some(result);
                i.test_started = None;
                false
            }
            Some(_) => true,
            None => false,
        }
    }

    pub fn test_view(&self) -> Option<TestView> {
        let running = self.testing();
        let i = self.0.lock().unwrap();
        if running {
            let p = i.test_started.map_or(0.0, |t| {
                t.elapsed().as_secs_f32() / TEST_LENGTH.as_secs_f32()
            });
            Some(TestView::Running(p.min(1.0)))
        } else {
            i.last_result.clone().map(TestView::Done)
        }
    }

    /// Conexão caiu: o teste em andamento não vale.
    pub fn cancel_test(&self) {
        let mut i = self.0.lock().unwrap();
        i.test_started = None;
        i.test.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resumo_conta_picos_e_percentil() {
        let mut ms: Vec<f32> = vec![3.0; 95];
        ms.extend([60.0, 70.0, 80.0, 90.0, 200.0]);
        let s = Summary::of(&ms);
        assert_eq!(s.samples, 100);
        assert_eq!(s.spikes, 5);
        assert_eq!(s.max_ms, 200.0);
        assert_eq!(s.p95_ms, 60.0);
        assert!((s.avg_ms - 7.85).abs() < 0.01);
    }

    #[test]
    fn teste_junta_so_as_medidas_dele() {
        let n = NetStats::default();
        n.record(Duration::from_millis(5));
        n.start_test();
        assert!(n.testing());
        n.record(Duration::from_millis(80));
        assert!(matches!(n.test_view(), Some(TestView::Running(_))));
        assert_eq!(n.hour().samples, 2);
        n.cancel_test();
        assert!(!n.testing());
    }
}

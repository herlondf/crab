//! Som e microfone do servidor nos outros computadores.
//!
//! - O som de cada cliente vai para o servidor e toca na saída padrão dele (o headset),
//!   misturado com o som do próprio servidor e dos outros clientes.
//! - O microfone padrão do servidor vai para todos os clientes com o áudio ligado, que o veem
//!   como um microfone "Crab".
//!
//! O áudio vai sem compressão (PCM 16 bits, 48 kHz; o som em estéreo, o microfone em mono), em
//! pedaços de 20 ms, por uma conexão própria (`AudioOpen`), longe do teclado e do mouse. Na rede
//! local isso é pouco (cerca de 1,5 Mbit/s com os dois sentidos) e dispensa codec. Quem toca
//! guarda um pouco de áudio antes de começar ([`Jitter`]) para os picos do Wi-Fi não virarem
//! cortes.

// A mistura e a reamostragem são do servidor (Windows); no Linux só os testes as usam.
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::VecDeque;

/// Taxa de amostragem no fio.
pub const RATE: u32 = 48_000;
/// Pedaço de 10 ms: 480 quadros (pedaço menor = menos espera antes de mandar).
pub const CHUNK_FRAMES: usize = (RATE / 100) as usize;
/// Canais do som (cliente → servidor) e do microfone (servidor → cliente).
pub const SOUND_CHANNELS: usize = 2;
pub const MIC_CHANNELS: usize = 1;

/// Buffer de quem toca: só começa com [`Jitter::START_MS`] guardado (e recomeça assim depois de
/// esvaziar). O atraso não cresce: acima de [`Jitter::TARGET_MS`] ele toca 1% mais rápido
/// (junta dois quadros em um a cada cem, inaudível) até voltar ao alvo; acima de
/// [`Jitter::MAX_MS`] (uma rajada da rede) joga o excesso fora de uma vez.
pub struct Jitter {
    channels: usize,
    samples: VecDeque<i16>,
    playing: bool,
    played: u64,
}

impl Jitter {
    /// Guardado antes de começar a tocar.
    pub const START_MS: usize = 30;
    /// O atraso que ele tenta manter.
    pub const TARGET_MS: usize = 40;
    /// Acima disso, descarta até voltar a [`Self::KEEP_MS`].
    pub const MAX_MS: usize = 120;
    pub const KEEP_MS: usize = 40;

    pub fn new(channels: usize) -> Self {
        Self {
            channels,
            samples: VecDeque::new(),
            playing: false,
            played: 0,
        }
    }

    fn ms(&self, ms: usize) -> usize {
        RATE as usize / 1000 * ms * self.channels
    }

    /// Chegou um pedaço (PCM 16 bits little endian, intercalado).
    pub fn push(&mut self, pcm: &[u8]) {
        self.samples.extend(
            pcm.as_chunks::<2>()
                .0
                .iter()
                .map(|b| i16::from_le_bytes(*b)),
        );
        if self.samples.len() > self.ms(Self::MAX_MS) {
            let excess = self.samples.len() - self.ms(Self::KEEP_MS);
            // Descarta quadros inteiros.
            let excess = excess - excess % self.channels;
            self.samples.drain(..excess);
        }
    }

    /// Um quadro (todos os canais), ou `None` (silêncio) enquanto enche.
    pub fn frame(&mut self, out: &mut [i16]) -> bool {
        if !self.playing {
            if self.samples.len() < self.ms(Self::START_MS) {
                return false;
            }
            self.playing = true;
        }
        if self.samples.len() < self.channels {
            self.playing = false; // esvaziou: espera encher de novo
            return false;
        }
        self.played += 1;
        // Acima do alvo: a cada cem quadros, dois viram um (a média), e o atraso vai caindo.
        let catch_up = self.played.is_multiple_of(100)
            && self.samples.len() >= self.ms(Self::TARGET_MS) + 2 * self.channels;
        for o in out.iter_mut().take(self.channels) {
            *o = self.samples.pop_front().unwrap_or(0);
        }
        if catch_up {
            for o in out.iter_mut().take(self.channels) {
                let next = self.samples.pop_front().unwrap_or(*o);
                *o = ((*o as i32 + next as i32) / 2) as i16;
            }
        }
        true
    }

    /// Atraso guardado agora, em ms.
    #[cfg(test)]
    fn level_ms(&self) -> usize {
        self.samples.len() / self.channels / (RATE as usize / 1000)
    }
}

/// Reamostragem linear de um fluxo contínuo (estado entre chamadas): para os dispositivos que
/// não trabalham em 48 kHz. Para voz e som de sistema basta.
pub struct Resampler {
    channels: usize,
    /// Quantos quadros de entrada por quadro de saída.
    step: f64,
    pos: f64,
    prev: Vec<f32>,
    next: Vec<f32>,
    primed: bool,
}

impl Resampler {
    pub fn new(channels: usize, from: u32, to: u32) -> Self {
        Self {
            channels,
            step: from as f64 / to as f64,
            pos: 0.0,
            prev: vec![0.0; channels],
            next: vec![0.0; channels],
            primed: false,
        }
    }

    /// Converte um bloco intercalado; a saída é acrescentada em `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let c = self.channels;
        if (self.step - 1.0).abs() < f64::EPSILON {
            out.extend_from_slice(input);
            return;
        }
        for frame in input.chunks_exact(c) {
            if !self.primed {
                self.next.copy_from_slice(frame);
                self.prev.copy_from_slice(frame);
                self.primed = true;
                continue;
            }
            self.prev.copy_from_slice(&self.next);
            self.next.copy_from_slice(frame);
            // Quadros de saída entre `prev` (0) e `next` (1).
            while self.pos < 1.0 {
                let t = self.pos as f32;
                for ch in 0..c {
                    out.push(self.prev[ch] + (self.next[ch] - self.prev[ch]) * t);
                }
                self.pos += self.step;
            }
            self.pos -= 1.0;
        }
    }
}

pub fn i16_to_f32(s: i16) -> f32 {
    s as f32 / 32768.0
}

pub fn f32_to_i16(s: f32) -> i16 {
    (s.clamp(-1.0, 1.0) * 32767.0) as i16
}

// --------------------------------------------------------------------------- servidor

/// Servidor: mistura o som dos clientes na saída padrão e capta o microfone padrão.
pub mod server {
    use std::sync::Arc;

    use anyhow::Result;
    use tokio::sync::broadcast;

    use crate::server::ClientId;

    /// O áudio de um cliente conectado (sai da mistura ao ser solto).
    pub struct ClientAudio {
        id: ClientId,
        pub mic: broadcast::Receiver<Arc<Vec<u8>>>,
    }

    impl ClientAudio {
        /// Som que chegou dele.
        pub fn push(&self, pcm: &[u8]) {
            imp::push(self.id, pcm);
        }
    }

    impl Drop for ClientAudio {
        fn drop(&mut self) {
            imp::remove(self.id);
        }
    }

    pub fn register(id: ClientId, name: &str) -> Result<ClientAudio> {
        let mic = imp::add(id, name)?;
        Ok(ClientAudio { id, mic })
    }

    #[cfg(windows)]
    mod imp {
        use std::{
            collections::BTreeMap,
            sync::{Arc, Mutex, OnceLock},
        };

        use anyhow::{Context, Result};
        use cpal::{
            SampleFormat, SizedSample, StreamConfig,
            traits::{DeviceTrait, HostTrait, StreamTrait},
        };
        use tokio::sync::broadcast;
        use tracing::{info, warn};

        use super::super::{
            CHUNK_FRAMES, Jitter, MIC_CHANNELS, RATE, Resampler, SOUND_CHANNELS, f32_to_i16,
            i16_to_f32,
        };
        use crate::server::ClientId;

        static MIX: Mutex<BTreeMap<ClientId, Jitter>> = Mutex::new(BTreeMap::new());
        static MIC: OnceLock<broadcast::Sender<Arc<Vec<u8>>>> = OnceLock::new();
        static ENGINE: OnceLock<std::result::Result<(), String>> = OnceLock::new();

        fn mic() -> &'static broadcast::Sender<Arc<Vec<u8>>> {
            MIC.get_or_init(|| broadcast::channel(50).0)
        }

        pub fn add(id: ClientId, name: &str) -> Result<broadcast::Receiver<Arc<Vec<u8>>>> {
            if let Err(err) = ENGINE.get_or_init(start) {
                anyhow::bail!("o áudio do Windows não abriu: {err}");
            }
            MIX.lock().unwrap().insert(id, Jitter::new(SOUND_CHANNELS));
            info!(%name, "som e microfone ligados para este computador");
            Ok(mic().subscribe())
        }

        pub fn push(id: ClientId, pcm: &[u8]) {
            if let Some(j) = MIX.lock().unwrap().get_mut(&id) {
                j.push(pcm);
            }
        }

        pub fn remove(id: ClientId) {
            MIX.lock().unwrap().remove(&id);
        }

        /// Abre a saída e a entrada padrão numa thread que fica com elas (os fluxos do cpal
        /// não podem mudar de thread).
        fn start() -> std::result::Result<(), String> {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("crab-audio".into())
                .spawn(move || {
                    let host = cpal::default_host();
                    let out = open_output(&host);
                    let inp = open_input(&host);
                    match (&out, &inp) {
                        (Err(e), _) => {
                            let _ = tx.send(Err(format!("saída: {e:#}")));
                            return;
                        }
                        (_, Err(e)) => warn!("sem microfone para os outros computadores: {e:#}"),
                        _ => {}
                    }
                    let _ = tx.send(Ok(()));
                    // Os fluxos vivem enquanto esta thread viver.
                    let _keep = (out, inp);
                    loop {
                        std::thread::park();
                    }
                })
                .map_err(|e| e.to_string())?;
            rx.recv().map_err(|e| e.to_string())?
        }

        fn open_output(host: &cpal::Host) -> Result<cpal::Stream> {
            let dev = host
                .default_output_device()
                .context("sem saída de áudio padrão")?;
            let sup = dev.default_output_config()?;
            let config: StreamConfig = sup.config();
            info!(
                rate = config.sample_rate,
                canais = config.channels,
                formato = ?sup.sample_format(),
                "saída de áudio para o som dos outros computadores"
            );
            let stream = match sup.sample_format() {
                SampleFormat::F32 => build_output::<f32>(&dev, config)?,
                SampleFormat::I16 => build_output::<i16>(&dev, config)?,
                other => anyhow::bail!("formato da saída não suportado: {other:?}"),
            };
            stream.play()?;
            Ok(stream)
        }

        fn build_output<T>(dev: &cpal::Device, config: StreamConfig) -> Result<cpal::Stream>
        where
            T: SizedSample + cpal::FromSample<f32>,
        {
            let channels = config.channels as usize;
            let mut rs = Resampler::new(SOUND_CHANNELS, RATE, config.sample_rate);
            let mut pending: std::collections::VecDeque<f32> = Default::default();
            let mut mixed = Vec::new();
            let mut converted = Vec::new();
            Ok(dev.build_output_stream(
                config,
                move |data: &mut [T], _| {
                    let frames_needed = data.len() / channels;
                    // Mistura em 48 kHz até ter quadros suficientes depois de reamostrar.
                    while pending.len() / SOUND_CHANNELS < frames_needed {
                        mixed.clear();
                        {
                            let mut mix = MIX.lock().unwrap();
                            let mut frame = [0i16; SOUND_CHANNELS];
                            for _ in 0..CHUNK_FRAMES / 4 {
                                let mut acc = [0f32; SOUND_CHANNELS];
                                for j in mix.values_mut() {
                                    if j.frame(&mut frame) {
                                        for c in 0..SOUND_CHANNELS {
                                            acc[c] += i16_to_f32(frame[c]);
                                        }
                                    }
                                }
                                mixed.extend_from_slice(&acc);
                            }
                        }
                        converted.clear();
                        rs.process(&mixed, &mut converted);
                        pending.extend(converted.iter().copied());
                    }
                    for frame in data.chunks_exact_mut(channels) {
                        let l = pending.pop_front().unwrap_or(0.0).clamp(-1.0, 1.0);
                        let r = pending.pop_front().unwrap_or(0.0).clamp(-1.0, 1.0);
                        for (c, s) in frame.iter_mut().enumerate() {
                            let v = match (channels, c) {
                                (1, _) => (l + r) / 2.0,
                                (_, 0) => l,
                                (_, 1) => r,
                                _ => 0.0,
                            };
                            *s = T::from_sample(v);
                        }
                    }
                },
                |err| warn!("saída de áudio: {err}"),
                None,
            )?)
        }

        fn open_input(host: &cpal::Host) -> Result<cpal::Stream> {
            let dev = host
                .default_input_device()
                .context("sem microfone padrão")?;
            let sup = dev.default_input_config()?;
            let config: StreamConfig = sup.config();
            info!(
                rate = config.sample_rate,
                canais = config.channels,
                formato = ?sup.sample_format(),
                "microfone para os outros computadores"
            );
            let stream = match sup.sample_format() {
                SampleFormat::F32 => build_input::<f32>(&dev, config)?,
                SampleFormat::I16 => build_input::<i16>(&dev, config)?,
                other => anyhow::bail!("formato do microfone não suportado: {other:?}"),
            };
            stream.play()?;
            Ok(stream)
        }

        fn build_input<T>(dev: &cpal::Device, config: StreamConfig) -> Result<cpal::Stream>
        where
            T: SizedSample,
            f32: cpal::FromSample<T>,
        {
            use cpal::Sample;
            let channels = config.channels as usize;
            let mut rs = Resampler::new(MIC_CHANNELS, config.sample_rate, RATE);
            let mut mono = Vec::new();
            let mut at48 = Vec::new();
            let mut chunk: Vec<u8> = Vec::with_capacity(CHUNK_FRAMES * 2);
            Ok(dev.build_input_stream(
                config,
                move |data: &[T], _| {
                    let tx = mic();
                    if tx.receiver_count() == 0 {
                        return;
                    }
                    mono.clear();
                    for frame in data.chunks_exact(channels) {
                        let sum: f32 = frame.iter().map(|s| f32::from_sample(*s)).sum();
                        mono.push(sum / channels as f32);
                    }
                    at48.clear();
                    rs.process(&mono, &mut at48);
                    for s in &at48 {
                        chunk.extend_from_slice(&f32_to_i16(*s).to_le_bytes());
                        if chunk.len() == CHUNK_FRAMES * 2 {
                            let _ = tx.send(Arc::new(std::mem::take(&mut chunk)));
                            chunk.reserve(CHUNK_FRAMES * 2);
                        }
                    }
                },
                |err| warn!("microfone: {err}"),
                None,
            )?)
        }
    }

    #[cfg(not(windows))]
    mod imp {
        use std::sync::Arc;

        use anyhow::Result;
        use tokio::sync::broadcast;

        use crate::server::ClientId;

        pub fn add(_: ClientId, _: &str) -> Result<broadcast::Receiver<Arc<Vec<u8>>>> {
            anyhow::bail!("o som e o microfone do servidor só existem no Windows")
        }
        pub fn push(_: ClientId, _: &[u8]) {}
        pub fn remove(_: ClientId) {}
    }
}

// ----------------------------------------------------------------------------- cliente

/// Cliente (Linux): a saída "Crab" (o som vai para o servidor) e o microfone "Crab" (o
/// microfone do servidor), pelo PipeWire (`pactl`), e o GStreamer para captar e tocar.
#[cfg(target_os = "linux")]
pub mod client {
    use std::process::{Command, Stdio};

    use anyhow::{Context, Result, bail};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        process::{Child, ChildStdin},
        sync::mpsc,
    };
    use tracing::{debug, info, warn};

    use super::{CHUNK_FRAMES, MIC_CHANNELS, RATE, SOUND_CHANNELS};

    const SINK: &str = "crab_som";
    const MIC_SINK: &str = "crab_microfone_entrada";
    const MIC: &str = "crab_microfone";

    fn pactl(args: &[&str]) -> Result<String> {
        let out = Command::new("pactl")
            .args(args)
            .stderr(Stdio::piped())
            .output()
            .context("pactl não encontrado (instale pulseaudio-utils)")?;
        if !out.status.success() {
            bail!(
                "pactl {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    /// Tem tudo o que precisa (`pactl` e o GStreamer com PulseAudio)?
    pub fn tools_ok() -> bool {
        let gst = |e: &str| {
            Command::new("gst-inspect-1.0")
                .arg(e)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        // No modo de teste não há dispositivos "Crab": o pactl nem é usado.
        let ok = (test_mode() || pactl(&["info"]).is_ok())
            && gst("pulsesrc")
            && gst("pulsesink")
            && gst("rawaudioparse");
        if !ok {
            warn!(
                "para o som e o microfone do servidor, instale: Debian/Ubuntu `sudo apt install pulseaudio-utils gstreamer1.0-plugins-good gstreamer1.0-plugins-base`; Fedora `sudo dnf install pulseaudio-utils gstreamer1-plugins-good`"
            );
        }
        ok
    }

    /// Tira dispositivos do Crab que sobraram (o Crab saiu sem limpar). Chamado ao iniciar.
    pub fn cleanup_stale() {
        let Ok(list) = pactl(&["list", "short", "modules"]) else {
            return;
        };
        for line in list.lines() {
            if line.contains("crab_")
                && let Some(id) = line.split_whitespace().next()
            {
                let _ = pactl(&["unload-module", id]);
                debug!(id, "dispositivo de áudio do Crab que sobrou removido");
            }
        }
    }

    /// A saída e o microfone "Crab", que viram os padrões enquanto existirem. Soltar desfaz.
    pub struct Devices {
        modules: Vec<String>,
        prev_sink: Option<String>,
        prev_source: Option<String>,
    }

    impl Devices {
        pub fn create() -> Result<Self> {
            cleanup_stale();
            let prev_sink = pactl(&["get-default-sink"]).ok();
            let prev_source = pactl(&["get-default-source"]).ok();
            let mut d = Self {
                modules: Vec::new(),
                prev_sink,
                prev_source,
            };
            d.load(&[
                "load-module",
                "module-null-sink",
                &format!("sink_name={SINK}"),
                "sink_properties=device.description=\"Crab (som no servidor)\"",
            ])?;
            d.load(&[
                "load-module",
                "module-null-sink",
                &format!("sink_name={MIC_SINK}"),
                "sink_properties=device.description=\"Crab (entrada do microfone)\"",
            ])?;
            d.load(&[
                "load-module",
                "module-remap-source",
                &format!("master={MIC_SINK}.monitor"),
                &format!("source_name={MIC}"),
                "source_properties=device.description=\"Crab (microfone do servidor)\"",
            ])?;
            pactl(&["set-default-sink", SINK])?;
            pactl(&["set-default-source", MIC])?;
            info!(
                "som e microfone do servidor ligados (saída e microfone \"Crab\" são os padrões)"
            );
            Ok(d)
        }

        fn load(&mut self, args: &[&str]) -> Result<()> {
            let id = pactl(args)?;
            self.modules.push(id);
            Ok(())
        }
    }

    impl Drop for Devices {
        fn drop(&mut self) {
            if let Some(s) = &self.prev_sink
                && s != SINK
            {
                let _ = pactl(&["set-default-sink", s]);
            }
            if let Some(s) = &self.prev_source
                && s != MIC
            {
                let _ = pactl(&["set-default-source", s]);
            }
            for id in self.modules.iter().rev() {
                let _ = pactl(&["unload-module", id]);
            }
            info!("som e microfone do servidor desligados");
        }
    }

    /// Modo de teste (`CRAB_AUDIO_TEST=1`): um tom no lugar do som e nada de dispositivos
    /// "Crab" (o áudio deste computador não muda).
    pub fn test_mode() -> bool {
        std::env::var_os("CRAB_AUDIO_TEST").is_some_and(|v| v == "1")
    }

    /// Capta o que toca na saída "Crab": pedaços de 20 ms (PCM 16 bits, 48 kHz, estéreo).
    pub fn capture() -> Result<(Child, mpsc::Receiver<Vec<u8>>)> {
        let source: Vec<String> = if test_mode() {
            vec![
                "audiotestsrc".into(),
                "is-live=true".into(),
                "freq=440".into(),
            ]
        } else {
            vec![
                "pulsesrc".into(),
                format!("device={SINK}.monitor"),
                "latency-time=10000".into(),
                "buffer-time=30000".into(),
            ]
        };
        let mut child = tokio::process::Command::new("gst-launch-1.0")
            .arg("-q")
            .args(&source)
            .args([
                "!",
                "audioconvert",
                "!",
                "audioresample",
                "!",
                &format!(
                    "audio/x-raw,format=S16LE,rate={RATE},channels={SOUND_CHANNELS},layout=interleaved"
                ),
                "!",
                "fdsink",
                "fd=1",
                "sync=false",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("gst-launch-1.0")?;
        let mut out = child.stdout.take().context("sem saída do GStreamer")?;
        let (tx, rx) = mpsc::channel(25);
        tokio::spawn(async move {
            let mut buf = vec![0u8; CHUNK_FRAMES * SOUND_CHANNELS * 2];
            while out.read_exact(&mut buf).await.is_ok() {
                // Rede lenta: os pedaços velhos caem aqui, não acumulam.
                let _ = tx.try_send(buf.clone());
            }
        });
        Ok((child, rx))
    }

    /// Toca o microfone do servidor na entrada do microfone "Crab".
    pub fn playback() -> Result<(Child, ChildStdin)> {
        let sink: Vec<String> = if test_mode() {
            vec!["fakesink".into()]
        } else {
            vec![
                "pulsesink".into(),
                format!("device={MIC_SINK}"),
                "latency-time=10000".into(),
                "buffer-time=40000".into(),
                "sync=false".into(),
            ]
        };
        let mut child = tokio::process::Command::new("gst-launch-1.0")
            .args([
                "-q",
                "fdsrc",
                "fd=0",
                "!",
                "rawaudioparse",
                "use-sink-caps=false",
                "format=pcm",
                "pcm-format=s16le",
                &format!("sample-rate={RATE}"),
                &format!("num-channels={MIC_CHANNELS}"),
                "!",
                "audioconvert",
                "!",
                "audioresample",
                "!",
            ])
            .args(&sink)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("gst-launch-1.0")?;
        let stdin = child.stdin.take().context("sem entrada do GStreamer")?;
        Ok((child, stdin))
    }

    /// Escreve um pedaço do microfone (sem travar quem chamou por muito tempo).
    pub async fn write_mic(stdin: &mut ChildStdin, pcm: &[u8]) -> Result<()> {
        stdin.write_all(pcm).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(frames: usize, channels: usize, v: i16) -> Vec<u8> {
        (0..frames * channels)
            .flat_map(|_| v.to_le_bytes())
            .collect()
    }

    #[test]
    fn jitter_espera_encher_e_descarta_excesso() {
        let mut j = Jitter::new(2);
        let mut f = [0i16; 2];
        j.push(&pcm(CHUNK_FRAMES * 2, 2, 100)); // 20 ms: ainda não toca
        assert!(!j.frame(&mut f));
        j.push(&pcm(CHUNK_FRAMES, 2, 100)); // 30 ms: toca
        assert!(j.frame(&mut f));
        assert_eq!(f, [100, 100]);
        // Rajada de 400 ms: fica em 40 ms.
        j.push(&pcm(CHUNK_FRAMES * 40, 2, 7));
        assert_eq!(j.samples.len(), RATE as usize / 1000 * Jitter::KEEP_MS * 2);
    }

    #[test]
    fn jitter_acima_do_alvo_desce_sozinho() {
        let mut j = Jitter::new(2);
        let mut f = [0i16; 2];
        // 100 ms guardados (abaixo do corte de 120 ms), chegando no mesmo ritmo que toca.
        j.push(&pcm(CHUNK_FRAMES * 10, 2, 1));
        for _ in 0..1000 {
            // 1 s: chegam 10 ms e tocam 10 ms (480 quadros) por volta.
            j.push(&pcm(CHUNK_FRAMES, 2, 1));
            for _ in 0..CHUNK_FRAMES {
                j.frame(&mut f);
            }
        }
        // Depois de 10 s tocando, o atraso caiu para perto do alvo (40 ms).
        assert!(j.level_ms() <= Jitter::TARGET_MS + 2, "{} ms", j.level_ms());
    }

    #[test]
    fn reamostra_44100_para_48000() {
        let mut r = Resampler::new(1, 44_100, 48_000);
        let input: Vec<f32> = (0..44_100).map(|i| (i as f32 / 100.0).sin()).collect();
        let mut out = Vec::new();
        r.process(&input, &mut out);
        // Um segundo de entrada vira (quase) um segundo de saída.
        assert!((out.len() as i64 - 48_000).abs() < 10, "{}", out.len());
    }
}

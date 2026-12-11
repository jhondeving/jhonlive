use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use futures_util::StreamExt;
use gst::prelude::*;
use gstreamer as gst;
use parking_lot::Mutex;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use super::core::{DestState, DestStats, EncoderChannels, Shared};
use super::encoders;
use super::gpu::EncoderStatus;
use super::replay::{DEFAULT_REPLAY_SECS, ReplayBuffer};
use super::sources::SourceFrame;
use crate::config::{AudioSettings, Canvas, Config, Destination};
use crate::i18n::tr;
use crate::linux;
use crate::rtmp_url::RtmpUrl;

pub(super) enum Control {
    Stream { id: u64, canvas: Canvas, server: RtmpUrl, key: String },
    Record { path: PathBuf, temp: tempfile::NamedTempFile },
    SaveReplay(PathBuf),
    StopDestination(u64),
    StopStream,
    StopRecord,
    Audio(AudioSettings),
}

#[derive(Default)]
pub(super) struct Worker {
    commands: Option<UnboundedSender<Control>>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub fn start(
        &mut self,
        config: &Config,
        shared: &Arc<Shared>,
        encoder_tx: &Arc<Mutex<EncoderChannels>>,
    ) -> Result<()> {
        if self.commands.as_ref().is_some_and(|commands| !commands.is_closed()) {
            return Ok(());
        }
        self.join();
        let (commands, receiver) = mpsc::unbounded_channel();
        let (main_tx, main_rx) = crossbeam_channel::bounded::<Arc<SourceFrame>>(2);
        let (vert_tx, vert_rx) = crossbeam_channel::bounded::<Arc<SourceFrame>>(2);
        {
            let mut ch = encoder_tx.lock();
            ch.main = Some(main_tx);
            ch.vertical = Some(vert_tx);
        }
        let config = config.clone();
        let shared = shared.clone();
        let encoder_slot = encoder_tx.clone();
        let thread = std::thread::Builder::new().name("jhonlive-linux-output".into()).spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(anyhow::Error::from)
                .and_then(|runtime| runtime.block_on(run(&shared, &config, main_rx, vert_rx, receiver)));
            {
                let mut ch = encoder_slot.lock();
                ch.main = None;
                ch.vertical = None;
            }
            *shared.levels.lock() = Default::default();
            let mut stats = shared.stats.lock();
            stats.streaming = false;
            stats.recording = false;
            stats.encoders.clear();
            if let Err(error) = result {
                log::warn!("Salida Linux: {error:#}");
                stats.record_error = Some(format!("{error:#}"));
            }
            let _ = shared.preview_tx.try_send(());
        })?;
        self.commands = Some(commands);
        self.thread = Some(thread);
        Ok(())
    }

    pub fn send(&self, command: Control) -> Result<()> {
        let inactive = tr("El motor de salida no está activo.", "Output engine is not active.");
        self.commands.as_ref().context(inactive)?.send(command).map_err(|_| anyhow::anyhow!(inactive))?;
        Ok(())
    }

    pub fn destination_command(dest: &Destination, config: &Config) -> Result<Control> {
        let canvas = config.dest_canvas(dest);
        let dest = dest.for_stream();
        let (server, key) = linux::stream_parts(&dest.server, &dest.key)?;
        Ok(Control::Stream { id: dest.id, canvas, server, key })
    }

    pub fn stream_commands(config: &Config) -> Result<Vec<Control>> {
        let cmds: Vec<Control> = config
            .destinations
            .iter()
            .filter(|dest| dest.enabled && !dest.key.trim().is_empty())
            .map(|dest| Self::destination_command(dest, config))
            .collect::<Result<_>>()?;
        ensure!(!cmds.is_empty(), "{}", tr("Activa al menos un destino con clave de emisión.", "Enable at least one destination with a stream key."));
        Ok(cmds)
    }

    pub fn record_command(config: &Config) -> Result<(PathBuf, Control)> {
        let time = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S");
        let path = Path::new(&config.output.record_dir).join(format!("JhonLive_{time}_{}.mp4", crate::config::new_id()));
        let (path, temp) = linux::recording_parts(&path)?;
        Ok((path.clone(), Control::Record { path, temp }))
    }

    pub fn save_replay(&self, dir: &str) -> Result<PathBuf> {
        let time = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S");
        let path = Path::new(dir).join(format!("JhonLive_Replay_{time}.mp4"));
        self.send(Control::SaveReplay(path.clone()))?;
        Ok(path)
    }

    pub fn stop_destination(&self, id: u64) { let _ = self.send(Control::StopDestination(id)); }
    pub fn stop_stream(&self) { let _ = self.send(Control::StopStream); }
    pub fn stop_record(&self) -> Option<PathBuf> { let _ = self.send(Control::StopRecord); None }
    pub fn apply_audio(&self, audio: AudioSettings) { let _ = self.send(Control::Audio(audio)); }
    pub fn shutdown(&mut self) { self.commands.take(); }
    pub fn join(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn build_output_pipeline(config: &Config, allow_mic: bool, allow_system: bool) -> Result<gst::Pipeline> {
    gst::init().context("no se pudo inicializar GStreamer")?;
    let frame_rate = config.video.fps.clamp(15, 60);
    let (main_w, main_h) = (config.video.width.max(320), config.video.height.max(180));
    let (vert_w, vert_h) = (config.vertical.width.max(360), config.vertical.height.max(640));

    let main_enc = encoders::select_h264(config, main_w, main_h, config.output.video_bitrate_kbps, "encoder");

    let mut description = format!(
        "appsrc name=video_src is-live=true do-timestamp=true format=time \
         caps=video/x-raw,format=BGRA,width={main_w},height={main_h},framerate={frame_rate}/1,pixel-aspect-ratio=1/1 \
         ! queue leaky=downstream max-size-buffers=2 \
         ! valve name=encoding_gate drop=true drop-mode=forward-sticky-events \
         ! videorate skip-to-first=true max-duplication-time=100000000 ! {} \
         ! {} ! {} ! h264parse config-interval=-1 \
         ! video/x-h264,stream-format=avc,alignment=au \
         ! tee name=video_encoded allow-not-linked=true",
        main_enc.converter,
        main_enc.caps,
        main_enc.element,
    );

    if config.vertical.enabled {
        let vert_enc = encoders::select_h264(config, vert_w, vert_h, config.vertical.bitrate_kbps.max(1500), "encoder_vertical");
        description.push_str(&format!(
            " appsrc name=video_src_vertical is-live=true do-timestamp=true format=time \
             caps=video/x-raw,format=BGRA,width={vert_w},height={vert_h},framerate={frame_rate}/1,pixel-aspect-ratio=1/1 \
             ! queue leaky=downstream max-size-buffers=2 \
             ! valve name=encoding_gate_vertical drop=true drop-mode=forward-sticky-events \
             ! videorate skip-to-first=true max-duplication-time=100000000 ! {} \
             ! {} ! {} ! h264parse config-interval=-1 \
             ! video/x-h264,stream-format=avc,alignment=au \
             ! tee name=video_encoded_vertical allow-not-linked=true",
            vert_enc.converter,
            vert_enc.caps,
            vert_enc.element,
        ));
    }

    let has_pulse = gst::ElementFactory::find("pulsesrc").is_some();
    let has_dyn = gst::ElementFactory::find("audiodynamic").is_some();
    let mut audio: Vec<(&str, f32, bool)> = Vec::new();
    if has_pulse && allow_mic && config.audio.mic_enabled {
        audio.push(("pulsesrc name=microphone", if config.audio.mic_muted { 0. } else { config.audio.mic_volume }, true));
    }
    if has_pulse && allow_system && config.audio.system_enabled {
        audio.push(("pulsesrc name=desktop_audio device=@DEFAULT_MONITOR@", if config.audio.system_muted { 0. } else { config.audio.system_volume }, false));
    }
    if !audio.is_empty() {
        let audio_bitrate = config.output.audio_bitrate_kbps * 1000;
        description.push_str(&format!(
            " audiomixer name=audio_mix ignore-inactive-pads=true \
             ! level name=master_level interval=50000000 \
             ! valve name=audio_gate drop=true drop-mode=forward-sticky-events \
             ! avenc_aac bitrate={audio_bitrate} ! aacparse \
             ! audio/mpeg,mpegversion=4,stream-format=raw \
             ! tee name=audio_encoded allow-not-linked=true"
        ));
        for (index, (source, volume, is_mic)) in audio.iter().enumerate() {
            // Cadena de voz nativa (compresor soft-knee 3:1 + limitador hard-knee) sobre el micrófono.
            let voice_fx = if *is_mic && has_dyn {
                " ! audiodynamic characteristics=soft-knee mode=compressor threshold=0.25 ratio=0.35 \
                  ! audiodynamic characteristics=hard-knee mode=compressor threshold=0.92 ratio=0.05"
            } else {
                ""
            };
            description.push_str(&format!(
                " {source} ! queue name=audio_input_{index} leaky=downstream ! audioconvert ! audioresample \
                 ! audio/x-raw,format=F32LE,rate=48000,channels=2{voice_fx} ! volume name=volume_{index} volume={volume} \
                 ! level name=level_{index} interval=50000000 ! audio_mix."
            ));
        }
    }

    let pipeline = gst::parse::launch(&description)
        .context("no se pudo construir el pipeline de salida; comprueba los plugins de GStreamer")?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow!("GStreamer no devolvió un pipeline"))?;
    if let Some((source, id)) = pipeline.by_name("microphone").zip(config.audio.mic_device.as_ref()) {
        source.set_property("device", id);
    }
    Ok(pipeline)
}

fn build_output_pipeline_with_fallback(config: &Config) -> Result<gst::Pipeline> {
    for (allow_mic, allow_system, label) in [
        (true, true, "audio completo"),
        (true, false, "solo micrófono (sin monitor de escritorio)"),
        (false, false, "solo vídeo (sin pulsesrc)"),
    ] {
        match build_output_pipeline(config, allow_mic, allow_system) {
            Ok(pipeline) => {
                if !allow_mic || !allow_system {
                    log::warn!("Salida Linux iniciada en modo fallback: {label}");
                }
                return Ok(pipeline);
            }
            Err(err) => {
                log::warn!("Pipeline de salida ({label}) falló: {err:#}");
            }
        }
    }
    bail!("no se pudo inicializar el pipeline de salida de GStreamer")
}

/// Envoltorio zero-copy para entregar un `Arc<SourceFrame>` directamente a GStreamer
/// sin `malloc` ni `memcpy` (ahorra ~500 MB/s en 1080p60).
struct SharedFrameBytes(Arc<SourceFrame>);

impl AsRef<[u8]> for SharedFrameBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0.bgra
    }
}

fn spawn_appsrc_feeder(
    name: &str,
    appsrc: gstreamer_app::AppSrc,
    frame_rx: crossbeam_channel::Receiver<Arc<SourceFrame>>,
    stop: Arc<AtomicBool>,
) -> Result<JoinHandle<()>> {
    Ok(std::thread::Builder::new().name(name.into()).spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            match frame_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(frame) => {
                    let buffer = gst::Buffer::from_slice(SharedFrameBytes(frame));
                    if appsrc.push_buffer(buffer).is_err() {
                        break;
                    }
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            }
        }
        let _ = appsrc.end_of_stream();
    })?)
}

async fn run(
    shared: &Arc<Shared>,
    config: &Config,
    main_rx: crossbeam_channel::Receiver<Arc<SourceFrame>>,
    vert_rx: crossbeam_channel::Receiver<Arc<SourceFrame>>,
    mut controls: UnboundedReceiver<Control>,
) -> Result<()> {
    let pipeline = build_output_pipeline_with_fallback(config)?;
    let main_src = pipeline
        .by_name("video_src")
        .context("falta video_src")?
        .downcast::<gstreamer_app::AppSrc>()
        .map_err(|_| anyhow!("video_src no es AppSrc"))?;

    let stop_feeders = Arc::new(AtomicBool::new(false));
    let feeder_main = spawn_appsrc_feeder("jhonlive-appsrc-main", main_src, main_rx, stop_feeders.clone())?;
    let feeder_vert = if let Some(vert_el) = pipeline.by_name("video_src_vertical") {
        let vert_src = vert_el
            .downcast::<gstreamer_app::AppSrc>()
            .map_err(|_| anyhow!("video_src_vertical no es AppSrc"))?;
        Some(spawn_appsrc_feeder("jhonlive-appsrc-vert", vert_src, vert_rx, stop_feeders.clone())?)
    } else {
        drop(vert_rx);
        None
    };

    let replay = ReplayBuffer::new(DEFAULT_REPLAY_SECS);
    if let Some(tee) = pipeline.by_name("video_encoded")
        && let Some(pad) = tee.static_pad("sink")
    {
        let ring = replay.clone();
        pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
            if let Some(gst::PadProbeData::Buffer(ref buf)) = info.data {
                ring.push_video(pad.current_caps(), buf.as_ref());
            }
            gst::PadProbeReturn::Ok
        });
    }

    let mut outputs = Outputs::new(&pipeline, shared, &config.audio, replay);
    let result = async {
        pipeline.set_state(gst::State::Playing)?;
        let bus = pipeline.bus().context("falta el bus de GStreamer")?;
        let mut messages = bus.stream();
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                _ = ticker.tick() => outputs.refresh(),
                control = controls.recv() => match control {
                    Some(control) if !controls.is_closed() => outputs.control(control).await,
                    _ => break,
                },
                Some(message) = messages.next() => {
                    if outputs.handle_message(&message).await? {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
    .await;
    stop_feeders.store(true, Ordering::Relaxed);
    outputs.stop_record().await;
    outputs.stop_stream();
    let _ = pipeline.set_state(gst::State::Null);
    let _ = feeder_main.join();
    if let Some(feeder_vert) = feeder_vert {
        let _ = feeder_vert.join();
    }
    result
}

struct StreamEntry {
    canvas: Canvas,
    server: RtmpUrl,
    key: String,
    branch: Option<Branch>,
    sent_bytes: u64,
    attempts: u32,
    next_retry: Option<Instant>,
    last_error: String,
}

struct Outputs<'a> {
    pipeline: &'a gst::Pipeline,
    shared: &'a Shared,
    streams: HashMap<u64, StreamEntry>,
    stream_started: Option<Instant>,
    record: Option<(PathBuf, tempfile::NamedTempFile, Branch)>,
    last_sample: Instant,
    last_cpu_ticks: Option<u64>,
    audio: &'a AudioSettings,
    replay: ReplayBuffer,
}

impl<'a> Outputs<'a> {
    fn new(pipeline: &'a gst::Pipeline, shared: &'a Shared, audio: &'a AudioSettings, replay: ReplayBuffer) -> Self {
        {
            let mut st = shared.stats.lock();
            st.net_online = read_net_online();
            st.gpu_label = read_gpu_status();
        }
        Self {
            pipeline,
            shared,
            streams: HashMap::new(),
            stream_started: None,
            record: None,
            last_sample: Instant::now(),
            last_cpu_ticks: read_proc_cpu_ticks(),
            audio,
            replay,
        }
    }

    fn tee_for(canvas: Canvas) -> &'static str {
        match canvas {
            Canvas::Main => "video_encoded",
            Canvas::Vertical => "video_encoded_vertical",
        }
    }

    async fn control(&mut self, control: Control) {
        match control {
            Control::Stream { id, canvas, server, key } => {
                if let Some(mut old) = self.streams.remove(&id)
                    && let Some(mut b) = old.branch.take()
                {
                    b.remove(self.pipeline, true);
                }
                let result = Branch::connect(self.pipeline, Self::tee_for(canvas), Some((&server, &key)), None);
                let entry = match result {
                    Ok(branch) => {
                        if self.stream_started.is_none() {
                            self.stream_started = Some(Instant::now());
                        }
                        StreamEntry {
                            canvas,
                            server,
                            key,
                            branch: Some(branch),
                            sent_bytes: 0,
                            attempts: 0,
                            next_retry: None,
                            last_error: String::new(),
                        }
                    }
                    Err(error) => StreamEntry {
                        canvas,
                        server,
                        key: key.clone(),
                        branch: None,
                        sent_bytes: 0,
                        attempts: 1,
                        next_retry: Some(Instant::now() + Duration::from_secs(2)),
                        last_error: sanitize_stream_error(&error.to_string(), &key),
                    },
                };
                self.streams.insert(id, entry);
                self.sync_stream_stats(0.0);
            }
            Control::Record { path, temp } if self.record.is_none() => {
                // No mantener `stats.lock()` mientras GStreamer enlaza y sincroniza el bin.
                match Branch::connect(self.pipeline, "video_encoded", None, Some(temp.path())) {
                    Ok(branch) => {
                        self.record = Some((path, temp, branch));
                        let mut stats = self.shared.stats.lock();
                        stats.recording = true;
                        stats.record_secs = 0;
                        stats.record_bytes = 0;
                        stats.record_error = None;
                    }
                    Err(error) => {
                        self.shared.stats.lock().record_error = Some(error.to_string());
                    }
                }
                let _ = self.shared.preview_tx.try_send(());
            }
            Control::SaveReplay(path) => {
                if let Err(err) = self.replay.save_mp4(&path) {
                    log::warn!("Replay buffer: {err:#}");
                    self.shared.stats.lock().record_error = Some(format!("{err:#}"));
                } else {
                    log::info!("Replay guardado en {}", path.display());
                }
            }
            Control::StopDestination(id) => self.stop_destination(id),
            Control::StopStream => self.stop_stream(),
            Control::StopRecord => self.stop_record().await,
            Control::Audio(settings) => self.apply_audio(settings),
            _ => (),
        }
        self.update_gate();
        // Tras abrir la compuerta, solicita un keyframe inmediato para que el
        // archivo MP4 o el directo RTMP arranque sin esperar al siguiente GOP.
        if self.record.is_some() {
            Branch::request_keyframe(self.pipeline, "video_encoded");
        }
        if self.streams.values().any(|s| s.canvas == Canvas::Main && s.branch.is_some()) {
            Branch::request_keyframe(self.pipeline, "video_encoded");
        }
        if self.streams.values().any(|s| s.canvas == Canvas::Vertical && s.branch.is_some()) {
            Branch::request_keyframe(self.pipeline, "video_encoded_vertical");
        }
    }

    fn stop_destination(&mut self, id: u64) {
        if let Some(mut entry) = self.streams.remove(&id)
            && let Some(mut branch) = entry.branch.take()
        {
            branch.remove(self.pipeline, true);
        }
        if self.streams.is_empty() {
            self.stream_started = None;
        }
        self.sync_stream_stats(0.0);
        self.update_gate();
    }

    fn stop_stream(&mut self) {
        for (_, mut entry) in self.streams.drain() {
            if let Some(mut branch) = entry.branch.take() {
                branch.remove(self.pipeline, true);
            }
        }
        self.stream_started = None;
        let mut stats = self.shared.stats.lock();
        stats.streaming = false;
        stats.total_kbps = 0;
        for dest in &mut stats.dests {
            dest.state = Some(DestState::Stopped);
            dest.kbps = 0;
        }
        self.update_gate();
    }

    async fn stop_record(&mut self) {
        if let Some((path, temp, mut branch)) = self.record.take() {
            // Cierra primero la compuerta si no hay emisiones activas para cortar el flujo.
            self.update_gate();
            let pipeline = self.pipeline.clone();
            let result = tokio::task::spawn_blocking(move || {
                let finalized = branch.finalize_blocking();
                branch.remove(&pipeline, finalized.is_err());
                finalized.and_then(|()| linux::save_recording(&path, temp))
            })
            .await
            .unwrap_or_else(|e| Err(anyhow!("error cerrando grabación: {e}")));

            let mut stats = self.shared.stats.lock();
            stats.recording = false;
            stats.record_error = result.err().map(|error| format!("{error:#}"));
            drop(stats);
            let _ = self.shared.preview_tx.try_send(());
        }
        self.update_gate();
    }

    fn update_gate(&self) {
        let need_main = self.record.is_some()
            || self.streams.values().any(|s| s.canvas == Canvas::Main && s.branch.is_some());
        let need_vert = self.streams.values().any(|s| s.canvas == Canvas::Vertical && s.branch.is_some());
        let need_audio = need_main || need_vert;

        if let Some(gate) = self.pipeline.by_name("encoding_gate") {
            gate.set_property("drop", !need_main);
        }
        if let Some(gate) = self.pipeline.by_name("encoding_gate_vertical") {
            gate.set_property("drop", !need_vert);
        }
        if let Some(gate) = self.pipeline.by_name("audio_gate") {
            gate.set_property("drop", !need_audio);
        }
    }

    fn sync_stream_stats(&mut self, elapsed: f32) {
        let mut dests = Vec::with_capacity(self.streams.len());
        let mut total_kbps = 0u32;
        for (&id, entry) in &mut self.streams {
            let (state, kbps) = if let Some(branch) = &entry.branch {
                let bytes = branch.sink.property::<gst::Structure>("stats").get::<u64>("out-bytes-total").unwrap_or_default();
                let live = bytes > 0 && branch.sink.property::<Option<gst::Sample>>("last-sample").is_some();
                let kbps = if elapsed > 0.2 {
                    let rate = (bytes.saturating_sub(entry.sent_bytes) as f32 / (125. * elapsed)) as u32;
                    entry.sent_bytes = bytes;
                    rate
                } else {
                    0
                };
                total_kbps = total_kbps.saturating_add(kbps);
                (if live { DestState::Live } else { DestState::Connecting }, kbps)
            } else {
                (DestState::Reconnecting { attempt: entry.attempts, error: entry.last_error.clone() }, 0)
            };
            dests.push(DestStats { id, state: Some(state), kbps, dropped_frames: 0, total_frames: 0 });
        }
        let mut stats = self.shared.stats.lock();
        stats.streaming = !self.streams.is_empty();
        stats.stream_secs = self.stream_started.map_or(0, |s| s.elapsed().as_secs());
        stats.total_kbps = total_kbps;
        stats.dests = dests;
    }

    fn refresh(&mut self) {
        // Reconexión automática para destinos RTMP caídos.
        let now = Instant::now();
        let due: Vec<u64> = self
            .streams
            .iter()
            .filter(|(_, e)| e.branch.is_none() && e.next_retry.is_some_and(|t| now >= t))
            .map(|(id, _)| *id)
            .collect();
        for id in due {
            if let Some(entry) = self.streams.get_mut(&id) {
                match Branch::connect(self.pipeline, Self::tee_for(entry.canvas), Some((&entry.server, &entry.key)), None) {
                    Ok(branch) => {
                        entry.branch = Some(branch);
                        entry.sent_bytes = 0;
                        entry.next_retry = None;
                        entry.last_error.clear();
                    }
                    Err(err) => {
                        entry.attempts = entry.attempts.saturating_add(1);
                        let wait = (2u64 << entry.attempts.min(3)).min(15);
                        entry.next_retry = Some(Instant::now() + Duration::from_secs(wait));
                        entry.last_error = sanitize_stream_error(&err.to_string(), &entry.key);
                    }
                }
            }
        }
        self.update_gate();

        let elapsed = self.last_sample.elapsed().as_secs_f32();
        if elapsed < 0.5 {
            return;
        }
        self.last_sample = Instant::now();
        self.sync_stream_stats(elapsed);

        let mut stats = self.shared.stats.lock();
        stats.net_online = read_net_online();
        stats.gpu_label = read_gpu_status();
        if let Some(mem_mb) = read_proc_rss_mb() {
            stats.mem_mb = mem_mb;
        }
        if let Some(ticks) = read_proc_cpu_ticks() {
            if let Some(prev) = self.last_cpu_ticks.replace(ticks) {
                // Linux USER_HZ es 100 ticks/segundo; normalizado al total de hilos (0..100 % real).
                let delta_secs = ticks.saturating_sub(prev) as f32 / 100.0;
                let cpus = std::thread::available_parallelism().map_or(1, |n| n.get()) as f32;
                stats.cpu_percent = (((delta_secs / elapsed) * 100.0) / cpus).clamp(0.0, 100.0);
            }
        }
        if let Some((_, temp, branch)) = &self.record {
            stats.record_secs = branch.started.elapsed().as_secs();
            stats.record_bytes = temp.as_file().metadata().map_or(0, |file| file.len());
        }
        let mut encoders = Vec::new();
        if stats.recording || self.streams.values().any(|s| s.canvas == Canvas::Main && s.branch.is_some()) {
            if let Some(factory) = self.pipeline.by_name("encoder").and_then(|e| e.factory()) {
                encoders.push(EncoderStatus {
                    name: encoders::label_for_factory(factory.name().as_str(), false),
                });
            }
        }
        if self.streams.values().any(|s| s.canvas == Canvas::Vertical && s.branch.is_some()) {
            if let Some(factory) = self.pipeline.by_name("encoder_vertical").and_then(|e| e.factory()) {
                encoders.push(EncoderStatus {
                    name: encoders::label_for_factory(factory.name().as_str(), true),
                });
            }
        }
        stats.encoders = encoders;
    }

    fn apply_audio(&self, settings: AudioSettings) {
        let channels = [
            (self.audio.mic_enabled, settings.mic_enabled && !settings.mic_muted, settings.mic_volume),
            (self.audio.system_enabled, settings.system_enabled && !settings.system_muted, settings.system_volume),
        ];
        for (index, (_, active, volume)) in channels.into_iter().filter(|(present, _, _)| *present).enumerate() {
            if let Some(element) = self.pipeline.by_name(&format!("volume_{index}")) {
                element.set_property("volume", f64::from(volume));
                element.set_property("mute", !active);
            }
        }
    }

    async fn handle_message(&mut self, message: &gst::Message) -> Result<bool> {
        let in_branch = |branch: &Branch| message.src().is_some_and(|src| src.has_as_ancestor(&branch.bin));
        match message.view() {
            gst::MessageView::Error(err) => {
                if let Some((&failed_id, _)) = self
                    .streams
                    .iter()
                    .find(|(_, e)| e.branch.as_ref().is_some_and(in_branch))
                {
                    if let Some(entry) = self.streams.get_mut(&failed_id) {
                        if let Some(mut branch) = entry.branch.take() {
                            branch.remove(self.pipeline, true);
                        }
                        entry.attempts = entry.attempts.saturating_add(1);
                        let wait = (2u64 << entry.attempts.min(3)).min(15);
                        entry.next_retry = Some(Instant::now() + Duration::from_secs(wait));
                        entry.last_error = sanitize_stream_error(&err.error().to_string(), &entry.key);
                    }
                    self.sync_stream_stats(0.0);
                    self.update_gate();
                } else if self.record.as_ref().is_some_and(|(_, _, branch)| in_branch(branch)) {
                    if let Some((_, _, mut branch)) = self.record.take() {
                        branch.remove(self.pipeline, true);
                    }
                    let mut stats = self.shared.stats.lock();
                    stats.recording = false;
                    stats.record_error = Some(tr("Falló la escritura del MP4.", "Could not write the MP4.").into());
                    self.update_gate();
                } else {
                    let msg = sanitize_all_keys(&err.error().to_string(), &self.streams);
                    let dbg = err.debug().map(|d| sanitize_all_keys(d.as_str(), &self.streams));
                    log::warn!("GStreamer error: {msg} ({dbg:?})");
                    bail!("{msg}");
                }
            }
            gst::MessageView::Warning(warning) => {
                let msg = sanitize_all_keys(&warning.error().to_string(), &self.streams);
                let dbg = warning.debug().map(|d| sanitize_all_keys(d.as_str(), &self.streams));
                log::warn!("GStreamer warning: {msg} ({dbg:?})");
            }
            gst::MessageView::Eos(..) => return Ok(self.streams.is_empty() && self.record.is_none()),
            gst::MessageView::Element(element) => {
                if let Some(level) = element.structure().filter(|structure| structure.name() == "level")
                    && let Ok(peaks) = level.get::<gst::glib::ValueArray>("peak")
                {
                    let amplitude = |channel: usize| {
                        peaks
                            .as_slice()
                            .get(channel)
                            .and_then(|value| value.get::<f64>().ok())
                            .map_or(0., |db| 10f64.powf(db / 20.) as f32)
                    };
                    let pair = (amplitude(0), amplitude(1));
                    let mut levels = self.shared.levels.lock();
                    let source = message.src().map(|src| src.name()).unwrap_or_default();
                    if source == "master_level" {
                        levels.master = pair;
                    } else if source == "level_0" && self.audio.mic_enabled {
                        levels.mic = pair;
                        levels.mic_live = true;
                        levels.mic_clipping = pair.0 >= 1. || pair.1 >= 1.;
                    } else {
                        levels.system = pair;
                        levels.system_live = true;
                    }
                }
            }
            _ => (),
        }
        Ok(false)
    }
}

/// Elimina cualquier aparición de la clave de emisión en mensajes de error de GStreamer.
fn sanitize_stream_error(message: &str, key: &str) -> String {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        message.to_string()
    } else {
        message.replace(trimmed, "[clave oculta]")
    }
}

fn sanitize_all_keys(message: &str, streams: &HashMap<u64, StreamEntry>) -> String {
    let mut sanitized = message.to_string();
    for entry in streams.values() {
        let key = entry.key.trim();
        if !key.is_empty() {
            sanitized = sanitized.replace(key, "[clave oculta]");
        }
    }
    sanitized
}

fn read_proc_rss_mb() -> Option<f32> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = text.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kb: f32 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024.0)
}

fn read_proc_cpu_ticks() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/stat").ok()?;
    let after_comm = text.rsplit_once(')')?.1;
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    // Después de ')': índice 11 = utime, índice 12 = stime.
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some(utime.saturating_add(stime))
}

/// Comprueba si existe al menos una interfaz de red real en estado `up`
/// leyendo `/sys/class/net/*/operstate` (sin tráfico ni pings artificiales).
fn read_net_online() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/class/net") else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == "lo"
            || name.starts_with("docker")
            || name.starts_with("br-")
            || name.starts_with("veth")
            || name.starts_with("virbr")
        {
            return false;
        }
        std::fs::read_to_string(entry.path().join("operstate"))
            .is_ok_and(|s| s.trim().eq_ignore_ascii_case("up"))
    })
}

enum GpuSysfsSource {
    BusyPercent(PathBuf),
    CurFreqMhz(PathBuf),
}

static GPU_SYSFS: std::sync::OnceLock<Option<GpuSysfsSource>> = std::sync::OnceLock::new();

fn detect_gpu_sysfs() -> Option<GpuSysfsSource> {
    let entries = std::fs::read_dir("/sys/class/drm").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let path = entry.path();
        let busy_path = path.join("device/gpu_busy_percent");
        if std::fs::read_to_string(&busy_path).is_ok_and(|s| s.trim().parse::<u32>().is_ok()) {
            return Some(GpuSysfsSource::BusyPercent(busy_path));
        }
        let freq_path = path.join("gt_cur_freq_mhz");
        if std::fs::read_to_string(&freq_path).is_ok_and(|s| s.trim().parse::<u32>().is_ok()) {
            return Some(GpuSysfsSource::CurFreqMhz(freq_path));
        }
    }
    None
}

/// Lee telemetría real de GPU desde sysfs Linux sin inventar valores:
/// - AMD (`amdgpu`): porcentaje real (`gpu_busy_percent`).
/// - Intel (`i915`/`xe`): frecuencia real actual (`gt_cur_freq_mhz`).
/// Descubre la ruta sysfs una única vez al inicio para evitar `read_dir` cada segundo.
fn read_gpu_status() -> Option<String> {
    match GPU_SYSFS.get_or_init(detect_gpu_sysfs).as_ref()? {
        GpuSysfsSource::BusyPercent(path) => {
            let pct = std::fs::read_to_string(path).ok()?.trim().parse::<u32>().ok()?;
            Some(format!("GPU {pct} %"))
        }
        GpuSysfsSource::CurFreqMhz(path) => {
            let mhz = std::fs::read_to_string(path).ok()?.trim().parse::<u32>().ok()?;
            Some(format!("GPU {mhz} MHz"))
        }
    }
}

struct Branch {
    bin: gst::Bin,
    sink: gst::Element,
    inputs: Vec<(gst::Element, gst::Pad, gst::Pad)>,
    started: Instant,
    has_video: Arc<AtomicBool>,
    eos: Arc<AtomicBool>,
}

impl Branch {
    fn connect(
        pipeline: &gst::Pipeline,
        video_tee_name: &str,
        stream: Option<(&RtmpUrl, &str)>,
        file: Option<&Path>,
    ) -> Result<Self> {
        let recording = file.is_some();
        let audio = pipeline.by_name("audio_encoded");
        let (mux, sink_name) = if recording {
            ("mp4mux start-time-selection=first faststart=true", "filesink")
        } else {
            ("flvmux streamable=true", "rtmp2sink")
        };
        let video_pad = if recording { "video_0" } else { "video" };
        let audio_pad = if recording { "audio_0" } else { "audio" };
        let queue = if recording {
            "queue max-size-buffers=0 max-size-bytes=0 max-size-time=0"
        } else {
            "queue leaky=downstream"
        };
        let mut description = format!(
            "{mux} name=mux ! {sink_name} name=sink sync=false async=false \
             {queue} name=video_input ! mux.{video_pad}"
        );
        if audio.is_some() {
            description.push_str(&format!(" {queue} name=audio_input ! mux.{audio_pad}"));
        }
        let bin = gst::parse::bin_from_description(&description, false)?;
        let sink = bin.by_name("sink").context("falta el destino de salida")?;
        if let Some((server, key)) = stream {
            if server.tls {
                sink.set_property_from_str("scheme", "rtmps");
            }
            sink.set_property("host", &server.host);
            sink.set_property("port", i32::from(server.port));
            sink.set_property("application", &server.app);
            sink.set_property("stream", key);
            sink.set_property("async-connect", false);
        }
        if let Some(file) = file {
            sink.set_property("location", file.to_str().context("la ruta MP4 no es UTF-8")?);
        }
        let has_video = Arc::new(AtomicBool::new(false));
        let eos = Arc::new(AtomicBool::new(false));
        let sink_pad = sink.static_pad("sink").context("falta el pad del destino")?;
        let ended = eos.clone();
        sink_pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
            if info.event().is_some_and(|event| event.type_() == gst::EventType::Eos) {
                ended.store(true, Ordering::Release);
            }
            gst::PadProbeReturn::Ok
        });
        let mut branch = Self { bin, sink, inputs: Vec::new(), started: Instant::now(), has_video, eos };
        pipeline.add(&branch.bin)?;
        let result = (|| {
            branch.bin.sync_state_with_parent()?;
            if let Some(audio) = audio {
                branch.link(audio, "audio_input", false)?;
            }
            let video_tee = pipeline.by_name(video_tee_name).context("falta el tee de vídeo")?;
            branch.link(video_tee.clone(), "video_input", true)?;
            Self::request_keyframe(pipeline, video_tee_name);
            Ok::<(), anyhow::Error>(())
        })();
        if let Err(error) = result {
            branch.remove(pipeline, true);
            return Err(error);
        }
        Ok(branch)
    }

    fn request_keyframe(pipeline: &gst::Pipeline, video_tee_name: &str) {
        if let Some(video_tee) = pipeline.by_name(video_tee_name) {
            let fku = gst::event::CustomUpstream::new(
                gst::Structure::builder("GstForceKeyUnit").field("all-headers", true).build(),
            );
            let _ = video_tee.send_event(fku);
        }
    }

    fn link(&mut self, tee: gst::Element, queue: &str, video: bool) -> Result<()> {
        let entry = self.bin.by_name(queue).and_then(|queue| queue.static_pad("sink")).context("falta la entrada de la rama")?;
        let first_key = self.has_video.clone();
        entry.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
            if first_key.load(Ordering::Acquire) {
                return gst::PadProbeReturn::Ok;
            }
            if video && info.buffer().is_some_and(|buffer| !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT)) {
                first_key.store(true, Ordering::Release);
                gst::PadProbeReturn::Ok
            } else {
                gst::PadProbeReturn::Drop
            }
        });
        let ghost = gst::GhostPad::builder_with_target(&entry)?.name(queue).build();
        ghost.set_active(true)?;
        self.bin.add_pad(&ghost)?;
        let output = tee.request_pad_simple("src_%u").context("no se pudo reservar una rama del codificador")?;
        let input = ghost.upcast::<gst::Pad>();
        let result = output.link(&input);
        self.inputs.push((tee, output, input));
        result?;
        Ok(())
    }

    /// Desconecta de forma segura cada pad del `tee` usando un probe `IDLE`
    /// para evitar deadlocks con `gst_tee_chain` cuando hay tráfico activo.
    fn disconnect(&mut self) -> Vec<gst::Pad> {
        self.inputs
            .drain(..)
            .map(|(tee, output, input)| {
                let detached = Arc::new(AtomicBool::new(false));
                let flag = detached.clone();
                let out_pad = output.clone();
                let in_pad = input.clone();
                let probe_id = output.add_probe(gst::PadProbeType::IDLE, move |_, _| {
                    let _ = out_pad.unlink(&in_pad);
                    flag.store(true, Ordering::Release);
                    gst::PadProbeReturn::Remove
                });
                let deadline = Instant::now() + Duration::from_millis(500);
                while !detached.load(Ordering::Acquire) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if !detached.load(Ordering::Acquire) {
                    if let Some(id) = probe_id {
                        output.remove_probe(id);
                    }
                    let _ = output.unlink(&input);
                }
                tee.release_request_pad(&output);
                input
            })
            .collect()
    }

    fn finalize_blocking(&mut self) -> Result<()> {
        let inputs = self.disconnect();
        ensure!(self.has_video.load(Ordering::Acquire), "{}", tr("No llegó vídeo al MP4.", "No video reached the MP4."));
        for input in inputs {
            ensure!(input.send_event(gst::event::Eos::new()), "{}", tr("No se pudo cerrar una pista MP4.", "Could not close an MP4 track."));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.eos.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                bail!("{}", tr("El MP4 no terminó de cerrarse.", "The MP4 did not finish closing."));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    fn remove(&mut self, pipeline: &gst::Pipeline, force_flush: bool) {
        let _ = self.disconnect();
        if force_flush {
            for name in ["video_input", "audio_input"] {
                if let Some(pad) = self.bin.by_name(name).and_then(|e| e.static_pad("sink")) {
                    let _ = pad.send_event(gst::event::FlushStart::new());
                    let _ = pad.send_event(gst::event::FlushStop::new(false));
                }
            }
        }
        self.bin.set_locked_state(true);
        let _ = self.bin.set_state(gst::State::Null);
        let _ = pipeline.remove(&self.bin);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Platform;

    #[tokio::test]
    async fn removing_a_recording_branch_keeps_the_other_output_running() -> Result<()> {
        gst::init()?;
        let pipeline = gst::parse::launch(
            "videotestsrc is-live=true ! video/x-raw,format=I420,width=160,height=90,framerate=30/1 \
             ! x264enc tune=zerolatency speed-preset=ultrafast key-int-max=15 \
             ! h264parse ! video/x-h264,stream-format=avc,alignment=au ! tee name=video_encoded allow-not-linked=true \
             audiotestsrc is-live=true ! audioconvert ! avenc_aac ! aacparse \
             ! audio/mpeg,mpegversion=4,stream-format=raw ! tee name=audio_encoded allow-not-linked=true",
        )?
        .downcast::<gst::Pipeline>()
        .unwrap();
        let directory = tempfile::tempdir()?;
        let first_file = directory.path().join("first.mp4");
        let second_file = directory.path().join("second.mp4");
        pipeline.set_state(gst::State::Playing)?;
        let result = async {
            let mut first = Branch::connect(&pipeline, "video_encoded", None, Some(&first_file))?;
            tokio::time::sleep(Duration::from_millis(750)).await;
            let mut second = Branch::connect(&pipeline, "video_encoded", None, Some(&second_file))?;
            let frames = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let count = frames.clone();
            let second_video = second.bin.by_name("video_input").unwrap().static_pad("src").unwrap();
            second_video.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                count.fetch_add(1, Ordering::Relaxed);
                gst::PadProbeReturn::Ok
            });
            tokio::time::sleep(Duration::from_millis(750)).await;
            first.finalize_blocking()?;
            first.remove(&pipeline, false);
            let previous = frames.load(Ordering::Relaxed);
            tokio::time::sleep(Duration::from_millis(500)).await;
            ensure!(frames.load(Ordering::Relaxed) > previous, "second branch stopped receiving video");
            second.finalize_blocking()?;
            second.remove(&pipeline, false);
            for path in [&first_file, &second_file] {
                let mp4 = std::fs::read(path)?;
                for tag in [b"moov", b"avc1", b"mp4a"] {
                    ensure!(mp4.windows(tag.len()).any(|w| w == tag), "falta {tag:?} en {}", path.display());
                }
            }
            Ok(())
        }
        .await;
        let _ = pipeline.set_state(gst::State::Null);
        result
    }

    #[tokio::test]
    async fn real_output_pipeline_starts_and_stops_recording_without_hanging() -> Result<()> {
        gst::init()?;
        let mut config = Config::default();
        config.video.width = 640;
        config.video.height = 360;
        config.video.fps = 30;
        let pipeline = build_output_pipeline(&config, false, false)?;
        let main_src = pipeline
            .by_name("video_src")
            .unwrap()
            .downcast::<gstreamer_app::AppSrc>()
            .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_feeder = stop.clone();
        let feeder = std::thread::spawn(move || {
            let frame_bytes = vec![64u8; 640 * 360 * 4];
            while !stop_feeder.load(Ordering::Relaxed) {
                if let Ok(mut buf) = gst::Buffer::with_size(frame_bytes.len()) {
                    if let Some(m) = buf.get_mut()
                        && let Ok(mut map) = m.map_writable()
                    {
                        map.copy_from_slice(&frame_bytes);
                    }
                    if main_src.push_buffer(buf).is_err() {
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(33));
            }
            let _ = main_src.end_of_stream();
        });

        let dir = tempfile::tempdir()?;
        let file = dir.path().join("rec.mp4");
        pipeline.set_state(gst::State::Playing)?;

        let result = async {
            let mut branch = Branch::connect(&pipeline, "video_encoded", None, Some(&file))?;
            pipeline.by_name("encoding_gate").unwrap().set_property("drop", false);
            tokio::time::sleep(Duration::from_millis(1000)).await;
            pipeline.by_name("encoding_gate").unwrap().set_property("drop", true);

            let pipe_clone = pipeline.clone();
            tokio::time::timeout(
                Duration::from_secs(6),
                tokio::task::spawn_blocking(move || {
                    let res = branch.finalize_blocking();
                    branch.remove(&pipe_clone, res.is_err());
                    res
                }),
            )
            .await
            .context("timeout al detener grabación (posible deadlock)")???;

            let verify_mp4 = |path: &Path| -> Result<()> {
                let mp4 = std::fs::read(path)?;
                let moov = mp4.windows(4).position(|w| w == b"moov").context("falta átomo moov en el MP4")?;
                let mdat = mp4.windows(4).position(|w| w == b"mdat").context("falta átomo mdat en el MP4")?;
                ensure!(mp4.windows(4).any(|w| w == b"avc1"), "falta pista avc1 en el MP4");
                ensure!(moov < mdat, "faststart debe colocar moov antes de mdat");
                if let Ok(dec) = std::process::Command::new("ffmpeg")
                    .args(["-v", "error", "-i"])
                    .arg(path)
                    .args(["-f", "null", "-"])
                    .output()
                {
                    let stderr = String::from_utf8_lossy(&dec.stderr);
                    ensure!(dec.status.success() && stderr.trim().is_empty(), "ffmpeg detectó errores: {stderr}");
                }
                Ok(())
            };
            verify_mp4(&file)?;

            // Segunda grabación en el mismo pipeline tras 1.2s con compuerta cerrada:
            // comprueba que videorate no duplica frames del hueco y que el MP4 es reproducible.
            tokio::time::sleep(Duration::from_millis(1200)).await;
            let file2 = dir.path().join("rec2.mp4");
            let mut branch2 = Branch::connect(&pipeline, "video_encoded", None, Some(&file2))?;
            pipeline.by_name("encoding_gate").unwrap().set_property("drop", false);
            Branch::request_keyframe(&pipeline, "video_encoded");
            tokio::time::sleep(Duration::from_millis(1000)).await;
            pipeline.by_name("encoding_gate").unwrap().set_property("drop", true);

            let pipe_clone2 = pipeline.clone();
            tokio::time::timeout(
                Duration::from_secs(6),
                tokio::task::spawn_blocking(move || {
                    let res = branch2.finalize_blocking();
                    branch2.remove(&pipe_clone2, res.is_err());
                    res
                }),
            )
            .await
            .context("timeout en 2ª grabación")???;

            verify_mp4(&file2)?;
            Ok(())
        }
        .await;

        stop.store(true, Ordering::Relaxed);
        let _ = pipeline.set_state(gst::State::Null);
        let _ = feeder.join();
        result
    }

    #[test]
    fn tiktok_stream_validation_and_key_sanitization() {
        let cfg = Config::default();
        let mut tiktok = cfg.destinations.iter().find(|d| d.platform == Platform::TikTok).unwrap().clone();
        let secret = "tiktok-fictitious-key-999";

        // Sin URL ni clave -> rechazado.
        assert!(Worker::destination_command(&tiktok, &cfg).is_err());

        // URL inválida -> rechazado.
        tiktok.server = "http://127.0.0.1:1935/live".into();
        tiktok.key = secret.into();
        assert!(Worker::destination_command(&tiktok, &cfg).is_err());

        // Clave vacía -> rechazado.
        tiktok.server = "rtmp://127.0.0.1:1935/live".into();
        tiktok.key.clear();
        assert!(Worker::destination_command(&tiktok, &cfg).is_err());

        // Válido -> aceptado y el sanitizador oculta la clave en cualquier error.
        tiktok.key = secret.into();
        let cmd = Worker::destination_command(&tiktok, &cfg).expect("destino TikTok RTMP válido");
        assert!(matches!(cmd, Control::Stream { .. }));
        let sanitized = sanitize_stream_error(&format!("rtmp2sink error on stream {secret}"), secret);
        assert!(!sanitized.contains(secret));
        assert!(sanitized.contains("[clave oculta]"));
    }

    #[tokio::test]
    async fn local_rtmp_loopback_receives_handshake_from_tiktok_destination() -> Result<()> {
        gst::init()?;
        if gst::ElementFactory::find("rtmp2sink").is_none() || gst::ElementFactory::find("flvmux").is_none() {
            return Ok(());
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(false)?;

        let handshake_rx = std::thread::spawn(move || -> bool {
            use std::io::Read;
            let Ok((mut stream, _)) = listener.accept() else { return false };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            let mut c0 = [0u8; 1];
            // RTMP handshake inicia con byte C0 = 0x03.
            stream.read_exact(&mut c0).is_ok() && c0[0] == 0x03
        });

        let pipeline = gst::parse::launch(
            "videotestsrc is-live=true ! video/x-raw,format=I420,width=160,height=90,framerate=30/1 \
             ! x264enc tune=zerolatency speed-preset=ultrafast key-int-max=15 \
             ! h264parse ! video/x-h264,stream-format=avc,alignment=au ! tee name=video_encoded allow-not-linked=true",
        )?
        .downcast::<gst::Pipeline>()
        .unwrap();

        let url = crate::rtmp_url::validate_server(&format!("rtmp://127.0.0.1:{port}/live"))?;
        pipeline.set_state(gst::State::Playing)?;
        let mut branch = Branch::connect(&pipeline, "video_encoded", Some((&url, "dummy_tiktok_key")), None)?;
        tokio::time::sleep(Duration::from_millis(600)).await;
        branch.remove(&pipeline, true);
        let _ = pipeline.set_state(gst::State::Null);

        let got_rtmp_c0 = handshake_rx.join().unwrap_or(false);
        ensure!(got_rtmp_c0, "rtmp2sink no envió el handshake RTMP (C0=0x03) al servidor loopback local");
        Ok(())
    }
}

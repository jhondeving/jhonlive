use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Instant;

use anyhow::Result;
use parking_lot::Mutex;

use super::{
    compositor::Compositor,
    enhanced::EnhancedState,
    gpu::EncoderStatus,
    session,
    sources::SourceFrame,
    sys::PixelBuffer,
};
use crate::config::{
    AudioSettings, Canvas, ChatHighlight, ChatMessage, Config, Crop, Destination, Layout, Rect,
    Scene, SourceKind, TransitionSettings, TwitchAlert, VideoSettings,
};

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DestState {
    Connecting,
    Live,
    Reconnecting { attempt: u32, error: String },
    Failed(String),
    Stopped,
}

#[derive(Clone, Debug)]
pub struct DestStats {
    pub id: u64,
    pub state: Option<DestState>,
    pub kbps: u32,
    pub dropped_frames: u64,
    pub total_frames: u64,
}

#[derive(Clone, Debug)]
pub struct CanvasBitrate {
    pub canvas: Canvas,
    pub current: u32,
    pub target: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub render_fps: f32,
    pub streaming: bool,
    pub recording: bool,
    pub stream_secs: u64,
    pub record_secs: u64,
    pub frames_failed: u64,
    pub frames_lagged: u64,
    pub total_kbps: u32,
    pub dests: Vec<DestStats>,
    pub bitrates: Vec<CanvasBitrate>,
    pub record_bytes: u64,
    pub record_error: Option<String>,
    pub cpu_percent: f32,
    pub mem_mb: f32,
    pub gpu_label: Option<String>,
    pub net_online: bool,
    pub enhanced: Option<EnhancedState>,
    pub encoders: Vec<EncoderStatus>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameHealth {
    Missing,
    #[allow(dead_code)]
    Black,
    Ok,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Levels {
    pub mic: (f32, f32),
    pub system: (f32, f32),
    pub master: (f32, f32),
    pub mic_live: bool,
    pub system_live: bool,
    pub mic_clipping: bool,
}

pub(super) struct EncoderChannels {
    pub main: Option<crossbeam_channel::Sender<Arc<SourceFrame>>>,
    pub vertical: Option<crossbeam_channel::Sender<Arc<SourceFrame>>>,
}

pub(super) struct Shared {
    pub stats: Mutex<Stats>,
    pub preview_main: Mutex<Option<(PixelBuffer, Instant)>>,
    pub preview_vertical: Mutex<Option<(PixelBuffer, Instant)>>,
    pub show_main: AtomicBool,
    pub show_vertical: AtomicBool,
    pub vertical_size: Mutex<Option<(u32, u32)>>,
    pub preview_size_main: Mutex<Option<(u32, u32)>>,
    pub preview_size_vertical: Mutex<Option<(u32, u32)>>,
    pub config_version: AtomicU64,
    pub preview_tx: async_channel::Sender<()>,
    pub preview_frames: AtomicU64,
    preview_seen: Mutex<Instant>,
    pub levels: Mutex<Levels>,
    pub native_sizes: Mutex<HashMap<u64, (f32, f32)>>,
    pub health: Mutex<Vec<(u64, FrameHealth)>>,
    pub transition: Mutex<TransitionSettings>,
    pub in_transition: AtomicBool,
    pub chat: Mutex<Arc<Vec<ChatMessage>>>,
    pub chat_highlight: Mutex<Option<ChatHighlight>>,
    pub twitch_alert: Mutex<Option<TwitchAlert>>,
}

#[derive(Clone)]
pub struct Engine {
    shared: Arc<Shared>,
    compositor: Arc<Mutex<Option<Compositor>>>,
    worker: Arc<Mutex<session::Worker>>,
    encoder_tx: Arc<Mutex<EncoderChannels>>,
    config: Arc<Mutex<Config>>,
}

impl Engine {
    pub fn new(config: &Config) -> (Self, async_channel::Receiver<()>) {
        let (preview_tx, preview_rx) = async_channel::bounded(1);
        let vertical_init = config.vertical.enabled.then_some((config.vertical.width, config.vertical.height));
        let shared = Arc::new(Shared {
            stats: Mutex::default(),
            preview_main: Mutex::default(),
            preview_vertical: Mutex::default(),
            show_main: AtomicBool::new(true),
            show_vertical: AtomicBool::new(config.vertical.enabled),
            vertical_size: Mutex::new(vertical_init),
            preview_size_main: Mutex::default(),
            preview_size_vertical: Mutex::default(),
            config_version: AtomicU64::new(1),
            preview_tx,
            preview_frames: AtomicU64::new(0),
            preview_seen: Mutex::new(Instant::now()),
            levels: Mutex::default(),
            native_sizes: Mutex::default(),
            health: Mutex::default(),
            transition: Mutex::new(config.transition.clone()),
            in_transition: AtomicBool::new(false),
            chat: Mutex::default(),
            chat_highlight: Mutex::default(),
            twitch_alert: Mutex::default(),
        });
        let config_arc = Arc::new(Mutex::new(config.clone()));
        let encoder_tx = Arc::new(Mutex::new(EncoderChannels { main: None, vertical: None }));
        let compositor = if cfg!(test) {
            None
        } else {
            Some(Compositor::start(config_arc.clone(), shared.clone(), encoder_tx.clone()))
        };
        let mut worker = session::Worker::default();
        if !cfg!(test) {
            // Arranca el pipeline de audio/salida en modo reposo para que los
            // vúmetros de micro y sistema funcionen antes de grabar o emitir.
            let _ = worker.start(config, &shared, &encoder_tx);
        }
        let engine = Self {
            shared,
            compositor: Arc::new(Mutex::new(compositor)),
            worker: Arc::new(Mutex::new(worker)),
            encoder_tx,
            config: config_arc,
        };
        (engine, preview_rx)
    }

    pub fn restart_capture(&self, _: &SourceKind) {}

    pub fn set_scene(&self, scene: &Scene) {
        let mut config = self.config.lock();
        if let Some(current) = config.scenes.iter_mut().find(|current| current.id == scene.id) {
            *current = scene.clone();
        } else {
            config.scenes.push(scene.clone());
        }
        config.active_scene = scene.id;
        self.shared.config_version.fetch_add(1, Ordering::Release);
    }

    pub fn set_scenes(&self, scenes: &[Scene]) {
        self.config.lock().scenes = scenes.to_vec();
        self.shared.config_version.fetch_add(1, Ordering::Release);
    }

    pub fn set_video(&self, video: &VideoSettings) {
        self.config.lock().video = video.clone();
        self.shared.config_version.fetch_add(1, Ordering::Release);
    }

    pub fn apply_audio(&self, audio: &AudioSettings) {
        self.config.lock().audio = audio.clone();
        self.worker.lock().apply_audio(audio.clone());
    }

    pub fn set_transition(&self, transition: TransitionSettings) {
        *self.shared.transition.lock() = transition;
    }

    pub fn set_vertical(&self, size: Option<(u32, u32)>) {
        *self.shared.vertical_size.lock() = size;
        let mut config = self.config.lock();
        config.vertical.enabled = size.is_some();
        if let Some((w, h)) = size {
            config.vertical.width = w;
            config.vertical.height = h;
        }
        if size.is_none() {
            *self.shared.preview_vertical.lock() = None;
        }
        self.shared.config_version.fetch_add(1, Ordering::Release);
    }

    pub fn set_source_geometry(&self, id: u64, canvas: Canvas, rect: Rect, crop: Crop) {
        let mut config = self.config.lock();
        let active = config.active_scene;
        if let Some(scene) = config.scenes.iter_mut().find(|s| s.id == active)
            && let Some(source) = scene.sources.iter_mut().find(|s| s.id == id)
        {
            let visible = source.layout(canvas).visible;
            source.set_layout(
                canvas,
                Layout { x: rect.0, y: rect.1, w: rect.2, h: rect.3, crop, visible },
            );
            self.shared.config_version.fetch_add(1, Ordering::Release);
        }
    }

    #[allow(dead_code)]
    pub fn in_transition(&self) -> bool {
        self.shared.in_transition.load(Ordering::Relaxed)
    }

    pub fn set_preview_canvases(&self, canvases: &[Canvas]) {
        let show_main = canvases.contains(&Canvas::Main);
        let show_vertical = canvases.contains(&Canvas::Vertical);
        self.shared.show_main.store(show_main, Ordering::Relaxed);
        self.shared.show_vertical.store(show_vertical, Ordering::Relaxed);
        if !show_main {
            *self.shared.preview_main.lock() = None;
        }
        if !show_vertical {
            *self.shared.preview_vertical.lock() = None;
        }
    }

    pub fn set_preview_size(&self, canvas: Canvas, width: u32, height: u32) {
        if width < 64 || height < 64 {
            return;
        }
        // Alinea a pares y acota a la resolución máxima de preview para evitar
        // sobrerenderizar y subir píxeles invisibles a GPUI.
        let (max_w, max_h) = match canvas {
            Canvas::Main => (crate::linux::PREVIEW_SIZE[0] as u32, crate::linux::PREVIEW_SIZE[1] as u32),
            Canvas::Vertical => (super::compositor::VERTICAL_PREVIEW_SIZE[0], super::compositor::VERTICAL_PREVIEW_SIZE[1]),
        };
        let w = (width.clamp(160, max_w) & !1).max(160);
        let h = (height.clamp(90, max_h) & !1).max(90);
        let slot = match canvas {
            Canvas::Main => &self.shared.preview_size_main,
            Canvas::Vertical => &self.shared.preview_size_vertical,
        };
        let mut guard = slot.lock();
        if *guard != Some((w, h)) {
            *guard = Some((w, h));
        }
    }
    pub fn preview_seen(&self) { *self.shared.preview_seen.lock() = Instant::now(); }
    pub fn preview_visible(&self) -> bool { self.shared.preview_seen.lock().elapsed() < std::time::Duration::from_secs(1) }
    pub fn native_size(&self, id: u64) -> Option<(f32, f32)> { self.shared.native_sizes.lock().get(&id).copied() }
    pub fn check_audio_devices(&self) {}

    pub fn set_twitch_alert(&self, alert: Option<TwitchAlert>) {
        *self.shared.twitch_alert.lock() = alert;
    }

    pub fn set_chat_highlight(&self, highlight: Option<ChatHighlight>) {
        *self.shared.chat_highlight.lock() = highlight;
    }

    pub fn chat_rect(&self, canvas: Canvas) -> Option<(f32, f32, f32, f32)> {
        self.shared.chat_highlight.lock().as_ref()?;
        let config = self.config.lock();
        let source = config
            .active_scene()
            .sources
            .iter()
            .find(|s| matches!(s.kind, SourceKind::Chat(_)))?;
        let layout = source.layout(canvas);
        layout.visible.then_some((layout.x, layout.y, layout.w, layout.h))
    }

    pub fn set_chat_messages(&self, messages: Vec<ChatMessage>) {
        *self.shared.chat.lock() = Arc::new(messages);
    }

    #[allow(dead_code)]
    pub fn chat_messages(&self) -> Arc<Vec<ChatMessage>> {
        self.shared.chat.lock().clone()
    }

    pub fn preview_frame(&self, canvas: Canvas) -> Option<PixelBuffer> {
        match canvas {
            Canvas::Main => self.shared.preview_main.lock().as_ref().map(|(frame, _)| frame.clone()),
            Canvas::Vertical => self.shared.preview_vertical.lock().as_ref().map(|(frame, _)| frame.clone()),
        }
    }

    pub fn frame_health(&self, _: &Scene) -> Vec<(u64, FrameHealth)> {
        self.shared.health.lock().clone()
    }

    pub fn levels(&self) -> Levels { *self.shared.levels.lock() }
    pub fn stats(&self) -> Stats { self.shared.stats.lock().clone() }
    pub fn is_streaming(&self) -> bool { self.shared.stats.lock().streaming }
    pub fn is_recording(&self) -> bool { self.shared.stats.lock().recording }

    pub fn start_stream(&self, config: &Config) -> Result<()> {
        let commands = session::Worker::stream_commands(config)?;
        let mut worker = self.worker.lock();
        worker.start(config, &self.shared, &self.encoder_tx)?;
        for command in commands {
            worker.send(command)?;
        }
        Ok(())
    }

    pub fn start_record(&self, config: &Config) -> Result<PathBuf> {
        let (path, command) = session::Worker::record_command(config)?;
        let mut worker = self.worker.lock();
        worker.start(config, &self.shared, &self.encoder_tx)?;
        worker.send(command)?;
        Ok(path)
    }

    pub fn add_destination(&self, dest: &Destination, config: &Config) -> Result<()> {
        let command = session::Worker::destination_command(dest, config)?;
        let mut worker = self.worker.lock();
        worker.start(config, &self.shared, &self.encoder_tx)?;
        worker.send(command)
    }

    pub fn remove_destination(&self, id: u64) {
        self.worker.lock().stop_destination(id);
    }

    pub fn resync_stream(&self) -> bool { false }
    pub fn save_replay(&self) -> Result<PathBuf> {
        let dir = self.config.lock().output.record_dir.clone();
        self.worker.lock().save_replay(&dir)
    }
    pub fn stop_stream(&self) { self.worker.lock().stop_stream(); }
    pub fn stop_record(&self) -> Option<PathBuf> { self.worker.lock().stop_record() }
    pub fn wait_for_outputs(&self) { self.worker.lock().join(); }

    pub fn shutdown(&self) {
        self.worker.lock().shutdown();
        if let Some(mut comp) = self.compositor.lock().take() {
            comp.shutdown();
        }
    }
}

//! Fuentes de vídeo e imagen nativas para Linux (PipeWire, V4L2, archivos, texto y color).

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use cosmic_text::{Align, Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache, Weight};
use futures_util::StreamExt;
use gst::prelude::*;
use gstreamer as gst;
use parking_lot::Mutex;

use super::browser;
use crate::config::{
    BackgroundMode, BackgroundStyle, BrowserSource, CountdownFont, CountdownWeight, Scene, Source, SourceKind,
    TextAlignment, TextAppearance,
};
use crate::linux::{self, CaptureSource};

/// Fotograma inmutable en BGRA listo para componer en el lienzo.
pub struct SourceFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

struct SourceSlot {
    frame: Mutex<Option<(Arc<SourceFrame>, Instant)>>,
    stop: Arc<AtomicBool>,
    active: AtomicBool,
    generation: Arc<AtomicU64>,
}

impl SourceSlot {
    fn new(generation: Arc<AtomicU64>) -> Arc<Self> {
        Arc::new(Self {
            frame: Mutex::new(None),
            stop: Arc::new(AtomicBool::new(false)),
            active: AtomicBool::new(true),
            generation,
        })
    }

    fn set_active(&self, active: bool) {
        self.active.store(active, Ordering::Relaxed);
    }

    fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    fn set(&self, frame: Arc<SourceFrame>) {
        *self.frame.lock() = Some((frame, Instant::now()));
        self.generation.fetch_add(1, Ordering::Release);
    }

    fn get(&self) -> Option<(Arc<SourceFrame>, Instant)> {
        self.frame.lock().clone()
    }
}

#[derive(Clone, PartialEq, Eq)]
enum SourceKey {
    Display,
    Window,
    Camera(String),
    Image(String),
    Video { path: String, looping: bool, muted: bool },
    Color(u32),
    Background { rgb: u32, style: BackgroundStyle },
    Text { text: String, size_x10: u32, rgb: u32, appearance: TextAppearance },
    Countdown { text: String, size_x10: u32, rgb: u32 },
    Browser(BrowserSource),
}

impl SourceKey {
    fn from_source(source: &Source, now_ms: u64) -> Option<Self> {
        match &source.kind {
            SourceKind::Display { .. } => Some(Self::Display),
            SourceKind::Window { .. } => Some(Self::Window),
            SourceKind::Camera { device_id } => Some(Self::Camera(device_id.clone())),
            SourceKind::Image { path } => Some(Self::Image(path.clone())),
            SourceKind::Video { path, looping, muted } => {
                Some(Self::Video { path: path.clone(), looping: *looping, muted: *muted })
            }
            SourceKind::Color { rgb } => Some(match source.background {
                Some(style) => Self::Background { rgb: *rgb, style },
                None => Self::Color(*rgb),
            }),
            SourceKind::Text { text, size, rgb } => {
                Some(Self::Text {
                    text: text.clone(),
                    size_x10: (*size * 10.0).round() as u32,
                    rgb: *rgb,
                    appearance: source.text_appearance,
                })
            }
            SourceKind::Countdown(c) => Some(Self::Countdown {
                text: c.display_text(now_ms),
                size_x10: (c.style.size * 10.0).round() as u32,
                rgb: c.style.rgb,
            }),
            SourceKind::Browser(b) => Some(Self::Browser(b.clone())),
            _ => None,
        }
    }

    /// Las sesiones de captura en vivo (PipeWire pantalla/ventana y cámara V4L2)
    /// se mantienen calientes al cambiar de escena u ocultar con el ojo, para
    /// no volver a abrir el diálogo del portal ni provocar cortes en directo.
    fn keep_warm(&self) -> bool {
        matches!(self, Self::Display | Self::Window | Self::Camera(_) | Self::Browser(_))
    }
}

struct RunningSource {
    key: SourceKey,
    slot: Arc<SourceSlot>,
    thread: Option<JoinHandle<()>>,
}

impl RunningSource {
    fn stop(mut self) {
        self.slot.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

pub struct SourceManager {
    sources: HashMap<u64, RunningSource>,
    generation: Arc<AtomicU64>,
    font_system: FontSystem,
    swash_cache: SwashCache,
    image_cache: HashMap<String, (Option<SystemTime>, Arc<SourceFrame>)>,
    gradient_cache: HashMap<u32, Arc<SourceFrame>>,
}

impl SourceManager {
    pub fn new() -> Self {
        Self {
            sources: HashMap::new(),
            generation: Arc::new(AtomicU64::new(0)),
            font_system: FontSystem::new(),
            swash_cache: SwashCache::new(),
            image_cache: HashMap::new(),
            gradient_cache: HashMap::new(),
        }
    }

    /// Contador monotónico que solo avanza cuando alguna fuente produce un
    /// fotograma nuevo o cambia el conjunto de fuentes activas.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Sincroniza los productores con todas las escenas y la escena activa:
    /// - Arranca bajo demanda las fuentes visibles de la escena activa.
    /// - Mantiene vivas las sesiones PipeWire/V4L2 de otras escenas (u ocultas)
    ///   mientras sigan existiendo en la configuración.
    /// - Detiene únicamente las fuentes eliminadas o cuya entrada cambió.
    pub fn sync(&mut self, scenes: &[Scene], active_scene: &Scene, vertical_active: bool) {
        let now_ms = crate::config::now_ms();

        let mut all_existing: HashMap<u64, SourceKey> = HashMap::new();
        for scene in scenes {
            for source in &scene.sources {
                if let Some(key) = SourceKey::from_source(source, now_ms) {
                    all_existing.insert(source.id, key);
                }
            }
        }

        let mut active_visible: HashMap<u64, SourceKey> = HashMap::new();
        for source in &active_scene.sources {
            let visible = source.layout(crate::config::Canvas::Main).visible
                || (vertical_active && source.layout(crate::config::Canvas::Vertical).visible);
            if !visible {
                continue;
            }
            if let Some(key) = SourceKey::from_source(source, now_ms) {
                active_visible.insert(source.id, key);
            }
        }

        let to_remove: Vec<u64> = self
            .sources
            .iter()
            .filter(|(id, running)| {
                if running.key.keep_warm() {
                    all_existing.get(id) != Some(&running.key)
                } else {
                    active_visible.get(id) != Some(&running.key)
                }
            })
            .map(|(id, _)| *id)
            .collect();
        for id in to_remove {
            if let Some(running) = self.sources.remove(&id) {
                running.stop();
                self.generation.fetch_add(1, Ordering::Release);
            }
        }

        // Arranca bajo demanda solo las fuentes visibles de la escena activa.
        for (id, key) in &active_visible {
            if self.sources.contains_key(id) {
                continue;
            }
            let running = self.start_source(*id, key.clone());
            self.sources.insert(*id, running);
        }

        // Pausa la copia de frames en fuentes `keep_warm()` que están en otras escenas u ocultas.
        for (id, running) in &self.sources {
            running.slot.set_active(active_visible.contains_key(id));
        }
    }

    /// Devuelve el último fotograma disponible para una fuente.
    pub fn frame(&self, id: u64) -> Option<(Arc<SourceFrame>, Instant)> {
        self.sources.get(&id).and_then(|r| r.slot.get())
    }

    pub fn shutdown(&mut self) {
        for (_, running) in self.sources.drain() {
            running.stop();
        }
    }

    fn start_source(&mut self, id: u64, key: SourceKey) -> RunningSource {
        let slot = SourceSlot::new(self.generation.clone());
        let thread = match &key {
            SourceKey::Display => spawn_pipewire(id, CaptureSource::Monitor, slot.clone()),
            SourceKey::Window => spawn_pipewire(id, CaptureSource::Window, slot.clone()),
            SourceKey::Camera(device_id) => spawn_v4l2(id, device_id.clone(), slot.clone()),
            SourceKey::Video { path, looping, muted } => {
                spawn_video_file(id, path.clone(), *looping, *muted, slot.clone())
            }
            SourceKey::Image(path) => {
                let mtime = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
                let cached = self
                    .image_cache
                    .get(path)
                    .filter(|(t, _)| *t == mtime)
                    .map(|(_, f)| f.clone());
                if let Some(frame) = cached {
                    slot.set(frame);
                } else if let Some(frame) = load_image_bgra(path) {
                    if self.image_cache.len() >= 16 {
                        self.image_cache.clear();
                    }
                    self.image_cache.insert(path.clone(), (mtime, frame.clone()));
                    slot.set(frame);
                }
                None
            }
            SourceKey::Color(rgb) => {
                let frame = self
                    .gradient_cache
                    .entry(*rgb)
                    .or_insert_with(|| render_studio_gradient_bgra(*rgb))
                    .clone();
                slot.set(frame);
                None
            }
            SourceKey::Background { rgb, style } => {
                slot.set(render_background(*rgb, *style));
                None
            }
            SourceKey::Text { text, size_x10, rgb, .. } | SourceKey::Countdown { text, size_x10, rgb } => {
                let appearance = match &key {
                    SourceKey::Text { appearance, .. } => *appearance,
                    _ => TextAppearance::default(),
                };
                let frame = render_text_bgra(
                    &mut self.font_system, &mut self.swash_cache, text, *size_x10 as f32 / 10.0, *rgb, appearance,
                );
                slot.set(frame);
                None
            }
            SourceKey::Browser(spec) => {
                let target_slot = slot.clone();
                browser::spawn_browser(id, spec.clone(), slot.stop.clone(), move |frame| {
                    if target_slot.is_active() {
                        target_slot.set(frame);
                    }
                })
            }
        };
        RunningSource { key, slot, thread }
    }
}

impl Drop for SourceManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn render_background(rgb: u32, style: BackgroundStyle) -> Arc<SourceFrame> {
    let channels = |color: u32| [(color & 255) as u8, ((color >> 8) & 255) as u8, ((color >> 16) & 255) as u8, 255];
    let start = channels(rgb);
    if style.mode == BackgroundMode::Solid {
        return Arc::new(SourceFrame { width: 16, height: 16, bgra: start.repeat(16 * 16) });
    }
    let end = channels(style.edge_rgb);
    let middle = style.middle_rgb.map(channels);
    // Se escala al rectángulo de la capa, independientemente de su orientación.
    const SIZE: u32 = 384;
    let (sin, cos) = f32::from(style.angle % 360).to_radians().sin_cos();
    let span = cos.abs() + sin.abs();
    let cx = f32::from(style.center_x.min(100)) / 100.0;
    let cy = f32::from(style.center_y.min(100)) / 100.0;
    let radius = f32::from(style.radius.clamp(1, 100)) / 100.0;
    let mut bgra = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        let ny = y as f32 / (SIZE - 1) as f32;
        for x in 0..SIZE {
            let nx = x as f32 / (SIZE - 1) as f32;
            let amount = if style.mode == BackgroundMode::Radial {
                let t = ((nx - cx).hypot(ny - cy) / radius).min(1.0);
                t * t * (3.0 - 2.0 * t)
            } else {
                (0.5 + ((nx - 0.5) * cos + (ny - 0.5) * sin) / span).clamp(0.0, 1.0)
            };
            let (from, to, amount) = match middle {
                Some(middle) if amount < 0.5 => (start, middle, amount * 2.0),
                Some(middle) => (middle, end, amount * 2.0 - 1.0),
                None => (start, end, amount),
            };
            bgra.extend(from.into_iter().zip(to).map(|(a, b)| {
                (f32::from(a) + (f32::from(b) - f32::from(a)) * amount).round() as u8
            }));
        }
    }
    Arc::new(SourceFrame { width: SIZE, height: SIZE, bgra })
}

/// Genera un fondo degradado de estudio (malla radial dual sobre base oscura
/// con dithering sutil para evitar banding en H.264), derivado del color `rgb`.
fn render_studio_gradient_bgra(rgb: u32) -> Arc<SourceFrame> {
    const W: u32 = 640;
    const H: u32 = 360;
    let ar = ((rgb >> 16) & 0xFF) as f32 / 255.0;
    let ag = ((rgb >> 8) & 0xFF) as f32 / 255.0;
    let ab = (rgb & 0xFF) as f32 / 255.0;

    // Color secundario cálido tipo bronce/ámbar oscuro para acompañar el acento dorado.
    let br = (ar * 0.55 + ag * 0.20).clamp(0.0, 1.0);
    let bg = (ag * 0.42 + ar * 0.14).clamp(0.0, 1.0);
    let bb = (ab * 0.35 + ag * 0.08).clamp(0.0, 1.0);

    // Base oscura obsidiana cálida (#09090C).
    let base_r = 9.0 / 255.0;
    let base_g = 9.0 / 255.0;
    let base_b = 12.0 / 255.0;

    let mut bgra = vec![0u8; (W as usize) * (H as usize) * 4];
    for y in 0..H {
        let ny = y as f32 / (H - 1) as f32;
        for x in 0..W {
            let nx = x as f32 / (W - 1) as f32;

            // Foco principal arriba-izquierda (suave y amplio).
            let dx1 = (nx - 0.18) * 1.15;
            let dy1 = ny - 0.14;
            let g1 = (-(dx1 * dx1 + dy1 * dy1) * 2.4).exp() * 0.58;

            // Foco secundario abajo-derecha (toque turquesa/complementario).
            let dx2 = (nx - 0.88) * 1.1;
            let dy2 = ny - 0.86;
            let g2 = (-(dx2 * dx2 + dy2 * dy2) * 2.6).exp() * 0.50;

            // Sutil brillo central superior para dar profundidad.
            let dx3 = nx - 0.52;
            let dy3 = ny - 0.35;
            let g3 = (-(dx3 * dx3 + dy3 * dy3) * 3.5).exp() * 0.14;

            // Dithering ordenado 2x2 (±0.5 LSB) para cero banding en 8 bits.
            let dither = (((x & 1) * 2 + (y & 1)) as f32 / 4.0 - 0.375) / 255.0;

            let r = (base_r + ar * (g1 + g3) + br * g2 + dither).clamp(0.0, 1.0);
            let g = (base_g + ag * (g1 + g3) + bg * g2 + dither).clamp(0.0, 1.0);
            let b = (base_b + ab * (g1 + g3) + bb * g2 + dither).clamp(0.0, 1.0);

            let idx = ((y as usize) * (W as usize) + (x as usize)) * 4;
            bgra[idx] = (b * 255.0).round() as u8;
            bgra[idx + 1] = (g * 255.0).round() as u8;
            bgra[idx + 2] = (r * 255.0).round() as u8;
            bgra[idx + 3] = 255;
        }
    }
    Arc::new(SourceFrame { width: W, height: H, bgra })
}

fn load_image_bgra(path: &str) -> Option<Arc<SourceFrame>> {
    let img = match image::open(path) {
        Ok(img) => img.to_rgba8(),
        Err(err) => {
            log::warn!("No se pudo cargar imagen {path}: {err}");
            return None;
        }
    };
    let (width, height) = img.dimensions();
    let mut bgra = img.into_raw();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Some(Arc::new(SourceFrame { width, height, bgra }))
}

fn render_text_bgra(
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    text: &str,
    size: f32,
    rgb: u32,
    appearance: TextAppearance,
) -> Arc<SourceFrame> {
    let font_size = size.clamp(12.0, 240.0);
    let line_height = (font_size * 1.25).ceil();
    let mut buffer = Buffer::new(font_system, Metrics::new(font_size, line_height));
    buffer.set_size(Some(1920.0), None);
    let r = ((rgb >> 16) & 0xFF) as u8;
    let g = ((rgb >> 8) & 0xFF) as u8;
    let b = (rgb & 0xFF) as u8;
    let family = match appearance.font {
        CountdownFont::System | CountdownFont::Rounded => Family::SansSerif,
        CountdownFont::Serif => Family::Serif,
        CountdownFont::Mono => Family::Monospace,
    };
    let weight = match appearance.weight {
        CountdownWeight::Regular => Weight::NORMAL,
        CountdownWeight::Semibold => Weight::SEMIBOLD,
        CountdownWeight::Bold => Weight::BOLD,
        CountdownWeight::Black => Weight::BLACK,
    };
    let mut attrs = Attrs::new().family(family).weight(weight).color(Color::rgb(r, g, b));
    if appearance.tracking != 0 {
        attrs = attrs.letter_spacing(f32::from(appearance.tracking.clamp(-10, 30)) / 100.0);
    }
    let content = if text.is_empty() { " " } else { text };
    buffer.set_text(content, &attrs, Shaping::Advanced, None);
    buffer.shape_until_scroll(font_system, false);

    let mut max_w = 0.0f32;
    let mut lines = 0usize;
    for run in buffer.layout_runs() {
        max_w = max_w.max(run.line_w);
        lines += 1;
    }
    if let Some(alignment) = match appearance.alignment {
        TextAlignment::Natural => None,
        TextAlignment::Center => Some(Align::Center),
        TextAlignment::Right => Some(Align::Right),
    } {
        buffer.set_text(content, &attrs, Shaping::Advanced, Some(alignment));
        buffer.set_size(Some((max_w.ceil() + 1.0).clamp(1.0, 1920.0)), None);
        buffer.shape_until_scroll(font_system, false);
    }
    let pad = 16u32;
    let width = ((max_w.ceil() as u32) + pad * 2).clamp(32, 1920);
    let height = ((lines.max(1) as u32) * (line_height as u32) + pad * 2).clamp(32, 1080);
    let mut bgra = vec![0u8; (width as usize) * (height as usize) * 4];

    // Sombra suave bajo el texto para legibilidad sobre cualquier fondo.
    if appearance.shadow {
        buffer.draw(font_system, swash_cache, Color::rgb(0, 0, 0), |x, y, w, h, color| {
            let a = ((color.a() as u32 * 165) / 255) as u8;
            if a == 0 {
                return;
            }
            let px_x = x + pad as i32 + 2;
            let px_y = y + pad as i32 + 3;
            for dy in 0..h as i32 {
                let yy = px_y + dy;
                if yy < 0 || yy >= height as i32 {
                    continue;
                }
                for dx in 0..w as i32 {
                    let xx = px_x + dx;
                    if xx < 0 || xx >= width as i32 {
                        continue;
                    }
                    let idx = ((yy as usize) * (width as usize) + (xx as usize)) * 4;
                    bgra[idx + 3] = bgra[idx + 3].saturating_add(a);
                }
            }
        });
    }

    buffer.draw(font_system, swash_cache, Color::rgb(r, g, b), |x, y, w, h, color| {
        let a = color.a();
        if a == 0 {
            return;
        }
        let px_x = x + pad as i32;
        let px_y = y + pad as i32;
        for dy in 0..h as i32 {
            let yy = px_y + dy;
            if yy < 0 || yy >= height as i32 {
                continue;
            }
            for dx in 0..w as i32 {
                let xx = px_x + dx;
                if xx < 0 || xx >= width as i32 {
                    continue;
                }
                let idx = ((yy as usize) * (width as usize) + (xx as usize)) * 4;
                let dst_a = bgra[idx + 3] as u32;
                let src_a = a as u32;
                let out_a = src_a + dst_a * (255 - src_a) / 255;
                if out_a > 0 {
                    let blend = |src: u8, dst: u8| -> u8 {
                        ((src as u32 * src_a + dst as u32 * dst_a * (255 - src_a) / 255) / out_a) as u8
                    };
                    bgra[idx] = blend(color.b(), bgra[idx]);
                    bgra[idx + 1] = blend(color.g(), bgra[idx + 1]);
                    bgra[idx + 2] = blend(color.r(), bgra[idx + 2]);
                    bgra[idx + 3] = out_a as u8;
                }
            }
        }
    });

    Arc::new(SourceFrame { width, height, bgra })
}

fn attach_bgra_appsink(pipeline: &gst::Pipeline, slot: Arc<SourceSlot>) -> Result<()> {
    let sink = pipeline
        .by_name("sink")
        .context("falta appsink")?
        .downcast::<gstreamer_app::AppSink>()
        .map_err(|_| anyhow::anyhow!("sink no es AppSink"))?;
    let last_push = Mutex::new(None::<Instant>);
    let min_interval = Duration::from_millis(14);
    sink.set_callbacks(
        gstreamer_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                if !slot.is_active() {
                    return Ok(gst::FlowSuccess::Ok);
                }
                let now = Instant::now();
                {
                    let mut prev = last_push.lock();
                    if prev.is_some_and(|t| now.duration_since(t) < min_interval) {
                        return Ok(gst::FlowSuccess::Ok);
                    }
                    *prev = Some(now);
                }
                let caps = sample.caps().ok_or(gst::FlowError::Error)?;
                let structure = caps.structure(0).ok_or(gst::FlowError::Error)?;
                let width = structure.get::<i32>("width").map_err(|_| gst::FlowError::Error)? as u32;
                let height = structure.get::<i32>("height").map_err(|_| gst::FlowError::Error)? as u32;
                let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                let expected = (width as usize) * (height as usize) * 4;
                if map.size() >= expected && width > 0 && height > 0 {
                    slot.set(Arc::new(SourceFrame {
                        width,
                        height,
                        bgra: map.as_slice()[..expected].to_vec(),
                    }));
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    Ok(())
}

fn portal_tokens_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/state")))?;
    Some(base.join("midulive/portal_tokens.json"))
}

fn load_portal_token(source_id: u64) -> Option<String> {
    let path = portal_tokens_path()?;
    let text = std::fs::read_to_string(path).ok()?;
    let map: HashMap<String, String> = serde_json::from_str(&text).ok()?;
    map.get(&source_id.to_string()).cloned()
}

fn save_portal_token(source_id: u64, token: &str) {
    let Some(path) = portal_tokens_path() else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut map: HashMap<String, String> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    map.insert(source_id.to_string(), token.to_string());
    if let Ok(json) = serde_json::to_string_pretty(&map) {
        let _ = std::fs::write(path, json);
    }
}

fn clear_portal_token(source_id: u64) {
    let Some(path) = portal_tokens_path() else { return };
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    let Ok(mut map) = serde_json::from_str::<HashMap<String, String>>(&text) else { return };
    if map.remove(&source_id.to_string()).is_some()
        && let Ok(json) = serde_json::to_string_pretty(&map)
    {
        let _ = std::fs::write(path, json);
    }
}

fn spawn_pipewire(id: u64, kind: CaptureSource, slot: Arc<SourceSlot>) -> Option<JoinHandle<()>> {
    std::thread::Builder::new()
        .name(format!("midulive-pw-{id}"))
        .spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(anyhow::Error::from)
                .and_then(|rt| rt.block_on(run_pipewire(id, kind, &slot)));
            if let Err(err) = result {
                log::warn!("Fuente PipeWire {id}: {err:#}");
            }
        })
        .ok()
}

async fn run_pipewire(id: u64, kind: CaptureSource, slot: &Arc<SourceSlot>) -> Result<()> {
    gst::init().context("no se pudo inicializar GStreamer")?;
    let portal = linux::screencast_portal().await?;
    let saved_token = load_portal_token(id);
    let mut attempt_token = saved_token.clone();
    loop {
        let session = portal.create_session(Default::default()).await?;
        let mut closed = session.receive_closed().await?;
        let selected = {
            let selection = linux::select_screen_with_token(&portal, &session, kind, attempt_token.as_deref());
            tokio::pin!(selection);
            loop {
                tokio::select! {
                    res = &mut selection => break Some(res),
                    _ = closed.next() => break None,
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {
                        if slot.stop.load(Ordering::Relaxed) {
                            break None;
                        }
                    }
                }
            }
        };
        let Some(selected) = selected else {
            let _ = tokio::time::timeout(Duration::from_secs(1), session.close()).await;
            return Ok(());
        };
        let (fd, node, new_token) = match selected {
            Ok(ok) => ok,
            Err(err) if attempt_token.is_some() => {
                // Si el restore_token caducó o fue revocado, bórralo y reintenta una vez sin token.
                log::warn!("PipeWire restore_token caducado para fuente {id} ({err:#}); reintentando sin token");
                clear_portal_token(id);
                attempt_token = None;
                let _ = tokio::time::timeout(Duration::from_secs(1), session.close()).await;
                continue;
            }
            Err(err) => {
                let _ = tokio::time::timeout(Duration::from_secs(1), session.close()).await;
                return Err(err);
            }
        };
        if let Some(token) = new_token {
            save_portal_token(id, &token);
        }
        let result = async {
            if slot.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let dmabuf_desc = "pipewiresrc name=screen keepalive-time=1000 \
                ! queue leaky=downstream max-size-buffers=2 \
                ! video/x-raw(memory:DMABuf),format=DMA_DRM,drm-format=(string){AR24,XR24},pixel-aspect-ratio=1/1 \
                ! glupload name=screen_upload ! glcolorconvert ! video/x-raw(memory:GLMemory),format=BGRA \
                ! gldownload ! video/x-raw,format=BGRA \
                ! appsink name=sink max-buffers=1 drop=true sync=false wait-on-eos=false";
            let shm_desc = "pipewiresrc name=screen keepalive-time=1000 \
                ! queue leaky=downstream max-size-buffers=2 \
                ! videoconvert n-threads=0 ! video/x-raw,format=BGRA \
                ! appsink name=sink max-buffers=1 drop=true sync=false wait-on-eos=false";

            let (pipeline, mode_label) = match build_pw_pipeline(dmabuf_desc, true, fd.as_raw_fd(), node, slot.clone()) {
                Ok(p) => (p, "DMA-BUF (GPU)"),
                Err(_) => (build_pw_pipeline(shm_desc, false, fd.as_raw_fd(), node, slot.clone())?, "SHM (CPU)"),
            };
            let kind_label = match kind {
                CaptureSource::Monitor => "pantalla",
                CaptureSource::Window => "ventana",
                CaptureSource::Any => "pantalla/ventana",
            };
            log::info!("PipeWire fuente {id} ({kind_label}): iniciada en modo {mode_label}");

            let bus = pipeline.bus().context("falta bus de GStreamer")?;
            let mut messages = bus.stream();
            pipeline.set_state(gst::State::Playing)?;
            let mut fallback_needed = false;
            loop {
                tokio::select! {
                    _ = closed.next() => break,
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {
                        if slot.stop.load(Ordering::Relaxed) {
                            break;
                        }
                    }
                    Some(msg) = messages.next() => {
                        match msg.view() {
                            gst::MessageView::Error(err) => {
                                log::warn!("PipeWire DMA-BUF error: {} ({:?})", err.error(), err.debug());
                                fallback_needed = slot.get().is_none();
                                break;
                            }
                            gst::MessageView::Eos(..) => break,
                            _ => {}
                        }
                    }
                }
            }
            let _ = pipeline.set_state(gst::State::Null);

            if fallback_needed && !slot.stop.load(Ordering::Relaxed) {
                log::info!("PipeWire: reintentando captura en modo SHM/videoconvert");
                let pipeline = build_pw_pipeline(shm_desc, false, fd.as_raw_fd(), node, slot.clone())?;
                let bus = pipeline.bus().context("falta bus de GStreamer")?;
                let mut messages = bus.stream();
                pipeline.set_state(gst::State::Playing)?;
                loop {
                    tokio::select! {
                        _ = closed.next() => break,
                        _ = tokio::time::sleep(Duration::from_millis(50)) => {
                            if slot.stop.load(Ordering::Relaxed) {
                                break;
                            }
                        }
                        Some(msg) = messages.next() => {
                            match msg.view() {
                                gst::MessageView::Error(err) => {
                                    log::warn!("PipeWire SHM error: {}", err.error());
                                    break;
                                }
                                gst::MessageView::Eos(..) => break,
                                _ => {}
                            }
                        }
                    }
                }
                let _ = pipeline.set_state(gst::State::Null);
            }
            Ok(())
        }
        .await;
        let _ = tokio::time::timeout(Duration::from_secs(1), session.close()).await;
        return result;
    }
}

fn build_pw_pipeline(
    desc: &str,
    with_dmabuf_guard: bool,
    fd: i32,
    node: u32,
    slot: Arc<SourceSlot>,
) -> Result<gst::Pipeline> {
    let pipeline = gst::parse::launch(desc)?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow::anyhow!("GStreamer no devolvió un pipeline"))?;
    if with_dmabuf_guard {
        linux::guard_screen_upload(&pipeline)?;
    }
    let screen = pipeline.by_name("screen").context("falta pipewiresrc")?;
    screen.set_property("fd", fd);
    screen.set_property("path", node.to_string());
    attach_bgra_appsink(&pipeline, slot)?;
    Ok(pipeline)
}

fn spawn_v4l2(id: u64, device_id: String, slot: Arc<SourceSlot>) -> Option<JoinHandle<()>> {
    std::thread::Builder::new()
        .name(format!("midulive-cam-{id}"))
        .spawn(move || {
            if let Err(err) = run_v4l2(&device_id, &slot) {
                log::warn!("Cámara V4L2 ({device_id}): {err:#}");
            }
        })
        .ok()
}

fn run_v4l2(device_id: &str, slot: &Arc<SourceSlot>) -> Result<()> {
    gst::init().context("no se pudo inicializar GStreamer")?;
    let desc = "v4l2src name=cam ! queue leaky=downstream max-size-buffers=2 \
        ! decodebin ! videoconvert n-threads=0 ! video/x-raw,format=BGRA \
        ! appsink name=sink max-buffers=1 drop=true sync=false wait-on-eos=false";
    let pipeline = gst::parse::launch(desc)?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow::anyhow!("GStreamer no devolvió un pipeline"))?;
    if !device_id.is_empty() {
        if let Some(cam) = pipeline.by_name("cam") {
            cam.set_property("device", device_id);
        }
    }
    attach_bgra_appsink(&pipeline, slot.clone())?;
    let bus = pipeline.bus().context("falta bus de GStreamer")?;
    pipeline.set_state(gst::State::Playing)?;
    while !slot.stop.load(Ordering::Relaxed) {
        if let Some(msg) = bus.timed_pop_filtered(
            gst::ClockTime::from_mseconds(50),
            &[gst::MessageType::Error, gst::MessageType::Eos],
        ) {
            if let gst::MessageView::Error(err) = msg.view() {
                log::warn!("Cámara V4L2 error: {}", err.error());
            }
            break;
        }
    }
    let _ = pipeline.set_state(gst::State::Null);
    Ok(())
}

fn spawn_video_file(
    id: u64,
    path: String,
    looping: bool,
    muted: bool,
    slot: Arc<SourceSlot>,
) -> Option<JoinHandle<()>> {
    std::thread::Builder::new()
        .name(format!("midulive-vid-{id}"))
        .spawn(move || {
            if let Err(err) = run_video_file(&path, looping, muted, &slot) {
                log::warn!("Vídeo ({path}): {err:#}");
            }
        })
        .ok()
}

fn run_video_file(path: &str, looping: bool, muted: bool, slot: &Arc<SourceSlot>) -> Result<()> {
    gst::init().context("no se pudo inicializar GStreamer")?;
    // Solo se crea la rama de vídeo de forma estática; la de audio se conecta
    // dinámicamente cuando decodebin anuncia un pad `audio/*`, evitando que los
    // vídeos mudos se queden bloqueados en PREROLL.
    let pipeline = gst::Pipeline::new();
    let src = gst::ElementFactory::make("filesrc").name("src").property("location", path).build()?;
    let dec = gst::ElementFactory::make("decodebin").name("dec").build()?;
    let vqueue = gst::ElementFactory::make("queue").name("vqueue").build()?;
    let vconv = gst::ElementFactory::make("videoconvert").build()?;
    let vcaps = gst::ElementFactory::make("capsfilter")
        .property("caps", gst::Caps::builder("video/x-raw").field("format", "BGRA").build())
        .build()?;
    let vsink = gst::ElementFactory::make("appsink")
        .name("sink")
        .property("max-buffers", 1u32)
        .property("drop", true)
        .property("sync", true)
        .property("wait-on-eos", false)
        .build()?;

    pipeline.add_many([&src, &dec, &vqueue, &vconv, &vcaps, &vsink])?;
    src.link(&dec)?;
    gst::Element::link_many([&vqueue, &vconv, &vcaps, &vsink])?;

    let pipeline_weak = pipeline.downgrade();
    let vqueue_weak = vqueue.downgrade();
    dec.connect_pad_added(move |_, src_pad| {
        let Some(caps) = src_pad.current_caps().or_else(|| Some(src_pad.query_caps(None))) else { return };
        let Some(name) = caps.structure(0).map(|s| s.name()) else { return };
        if name.starts_with("video/") {
            if let Some(vq) = vqueue_weak.upgrade()
                && let Some(sink_pad) = vq.static_pad("sink")
                && !sink_pad.is_linked()
            {
                let _ = src_pad.link(&sink_pad);
            }
        } else if !muted && name.starts_with("audio/") {
            let Some(pipe) = pipeline_weak.upgrade() else { return };
            let Ok(aqueue) = gst::ElementFactory::make("queue").build() else { return };
            let Ok(aconv) = gst::ElementFactory::make("audioconvert").build() else { return };
            let Ok(aresample) = gst::ElementFactory::make("audioresample").build() else { return };
            let Ok(asink) = gst::ElementFactory::make("autoaudiosink").build() else { return };
            if pipe.add_many([&aqueue, &aconv, &aresample, &asink]).is_ok()
                && gst::Element::link_many([&aqueue, &aconv, &aresample, &asink]).is_ok()
            {
                for el in [&aqueue, &aconv, &aresample, &asink] {
                    let _ = el.sync_state_with_parent();
                }
                if let Some(sink_pad) = aqueue.static_pad("sink") {
                    let _ = src_pad.link(&sink_pad);
                }
            }
        }
    });

    attach_bgra_appsink(&pipeline, slot.clone())?;
    let bus = pipeline.bus().context("falta bus de GStreamer")?;
    pipeline.set_state(gst::State::Playing)?;
    while !slot.stop.load(Ordering::Relaxed) {
        if let Some(msg) = bus.timed_pop_filtered(
            gst::ClockTime::from_mseconds(50),
            &[gst::MessageType::Error, gst::MessageType::Eos],
        ) {
            match msg.view() {
                gst::MessageView::Eos(..) if looping => {
                    let _ = pipeline.seek_simple(
                        gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT,
                        gst::ClockTime::ZERO,
                    );
                }
                gst::MessageView::Error(err) => {
                    log::warn!("Vídeo error ({path}): {}", err.error());
                    break;
                }
                _ => break,
            }
        }
    }
    let _ = pipeline.set_state(gst::State::Null);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_middle_color_is_visible_in_a_linear_gradient() {
        let style: BackgroundStyle = serde_json::from_value(serde_json::json!({
            "mode": "Linear", "angle": 0, "edge_rgb": 0, "middle_rgb": 0xc08040
        })).unwrap();
        let frame = render_background(0, style);
        let pixel_at = |x| {
            let i = ((frame.height / 2 * frame.width + x) * 4) as usize;
            &frame.bgra[i..i + 4]
        };
        assert_eq!(pixel_at(0), [0, 0, 0, 255]);
        assert_eq!(pixel_at(frame.width - 1), [0, 0, 0, 255]);
        let midpoint = pixel_at(frame.width / 2);
        assert!(midpoint.iter().zip([0x40, 0x80, 0xc0, 255]).all(|(actual, expected)| actual.abs_diff(expected) <= 1), "{midpoint:?}");
    }

    #[test]
    fn radial_background_survives_loading_and_updates_its_pixels() {
        let mut scene = Scene::new("Escena");
        let source = Source::new("Fondo", SourceKind::Color { rgb: 0xffcb80 }, (1920, 1080));
        let id = source.id;
        let mut saved = serde_json::to_value(&source).unwrap();
        saved["background"] = serde_json::json!({
            "mode": "Radial", "edge_rgb": 0x151316, "center_x": 25, "center_y": 25, "radius": 65
        });
        scene.sources.push(serde_json::from_value(saved).unwrap());
        let mut sources = SourceManager::new();
        sources.sync(std::slice::from_ref(&scene), &scene, false);
        let (first, _) = sources.frame(id).unwrap();
        let pixel = |frame: &SourceFrame, x: u32, y: u32| {
            let offset = ((y * frame.width + x) * 4) as usize;
            <[u8; 4]>::try_from(&frame.bgra[offset..offset + 4]).unwrap()
        };
        assert_eq!(pixel(&first, first.width - 1, first.height - 1), [0x16, 0x13, 0x15, 255]);
        sources.sync(std::slice::from_ref(&scene), &scene, false);
        assert!(Arc::ptr_eq(&first, &sources.frame(id).unwrap().0));
        let mut saved = serde_json::to_value(&scene.sources[0]).unwrap();
        saved["background"]["edge_rgb"] = serde_json::json!(0x231d1b);
        scene.sources[0] = serde_json::from_value(saved).unwrap();
        sources.sync(std::slice::from_ref(&scene), &scene, false);
        let (second, _) = sources.frame(id).unwrap();
        assert_eq!(pixel(&second, second.width - 1, second.height - 1), [0x1b, 0x1d, 0x23, 255]);
    }

    #[test]
    fn text_appearance_is_saved_and_invalidates_the_raster() {
        let mut scene = Scene::new("Escena");
        let source = Source::new("Título", SourceKind::Text {
            text: "Título de prueba".to_string(), size: 56., rgb: 0xfff5e4,
        }, (1920, 1080));
        let id = source.id;
        let saved = serde_json::to_value(&source).unwrap();
        assert!(saved.get("text_appearance").is_none());
        scene.sources.push(serde_json::from_value(saved).unwrap());
        let mut sources = SourceManager::new();
        sources.sync(std::slice::from_ref(&scene), &scene, false);
        let (plain, _) = sources.frame(id).unwrap();
        scene.sources[0].text_appearance.tracking = 25;
        let saved = serde_json::to_string(&scene.sources[0]).unwrap();
        scene.sources[0] = serde_json::from_str(&saved).unwrap();
        assert_eq!(scene.sources[0].text_appearance.tracking, 25);
        sources.sync(std::slice::from_ref(&scene), &scene, false);
        let (styled, _) = sources.frame(id).unwrap();
        assert!(styled.width > plain.width);
        assert_ne!(styled.bgra, plain.bgra);
    }
    use crate::config::Countdown;

    #[test]
    fn countdown_uses_milliseconds_not_seconds() {
        let now = crate::config::now_ms();
        let mut countdown = Countdown::default();
        countdown.duration_secs = 300;
        countdown.start(now);
        let source = Source::new("Contador", SourceKind::Countdown(countdown), (1920, 1080));
        let Some(SourceKey::Countdown { text, .. }) = SourceKey::from_source(&source, now + 1000) else {
            panic!("se esperaba SourceKey::Countdown");
        };
        assert_eq!(text, "04:59");
    }
}

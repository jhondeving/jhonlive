//! Compositor multi-fuente nativo para Linux con soporte de doble lienzo
//! (Horizontal 16:9 y Vertical 9:16), transiciones suaves (Fade) y overlays
//! de chat y alertas de Twitch.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cosmic_text::{Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache};
use fast_image_resize::{
    FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
    images::{Image, ImageRef},
};
use parking_lot::Mutex;

use super::core::{EncoderChannels, FrameHealth, Shared};
use super::filters::{MaskCache, PreparedFilters};
use super::sources::{SourceFrame, SourceManager};
use super::transitions;
use crate::config::{
    Canvas, ChatHighlight, ChatMessage, Config, Countdown, Effects, Scene, SourceKind,
    TransitionKind, TwitchAlert, contain,
};
use crate::linux::PREVIEW_SIZE;

pub(super) const VERTICAL_PREVIEW_SIZE: [u32; 2] = [720, 1280];

pub fn countdown_size(_: &Countdown) -> Option<(f32, f32)> {
    None
}

pub struct Compositor {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Compositor {
    pub(super) fn start(
        config: Arc<Mutex<Config>>,
        shared: Arc<Shared>,
        encoder_tx: Arc<Mutex<EncoderChannels>>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name("midulive-compositor".into())
            .spawn(move || run_loop(config, shared, encoder_tx, stop_flag))
            .ok();
        Self { stop, thread }
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Compositor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct FadeState {
    kind: TransitionKind,
    started: Instant,
    duration: Duration,
    from_main: Option<Arc<SourceFrame>>,
    from_vertical: Option<Arc<SourceFrame>>,
}

/// Firma ligera de todo lo que afecta al resultado de un lienzo.
/// Si coincide con el fotograma anterior y no hay transición activa,
/// el compositor salta `compose_canvas`, `downscale_bgra` y la subida GPU.
#[allow(clippy::too_many_arguments)]
fn canvas_fingerprint(
    canvas_kind: Canvas,
    out_w: u32,
    out_h: u32,
    canvas_w: f32,
    canvas_h: f32,
    show_preview: bool,
    scene: &Scene,
    sources_gen: u64,
    chat_msgs: &[ChatMessage],
    chat_highlight: Option<&ChatHighlight>,
    twitch_alert: Option<&TwitchAlert>,
) -> u64 {
    let mut h = DefaultHasher::new();
    (canvas_kind as u8).hash(&mut h);
    out_w.hash(&mut h);
    out_h.hash(&mut h);
    canvas_w.to_bits().hash(&mut h);
    canvas_h.to_bits().hash(&mut h);
    show_preview.hash(&mut h);
    scene.id.hash(&mut h);
    sources_gen.hash(&mut h);
    scene.sources.len().hash(&mut h);
    for s in &scene.sources {
        s.id.hash(&mut h);
        s.opacity.to_bits().hash(&mut h);
        let l = s.layout(canvas_kind);
        l.visible.hash(&mut h);
        l.x.to_bits().hash(&mut h);
        l.y.to_bits().hash(&mut h);
        l.w.to_bits().hash(&mut h);
        l.h.to_bits().hash(&mut h);
        l.crop.left.to_bits().hash(&mut h);
        l.crop.top.to_bits().hash(&mut h);
        l.crop.right.to_bits().hash(&mut h);
        l.crop.bottom.to_bits().hash(&mut h);
        (s.effects.mask as u8).hash(&mut h);
        s.effects.radius.to_bits().hash(&mut h);
        s.effects.border_width.to_bits().hash(&mut h);
        s.effects.border_rgb.hash(&mut h);
        if let Some(ck) = &s.effects.chroma_key {
            true.hash(&mut h);
            ck.key_rgb.hash(&mut h);
            ck.similarity.to_bits().hash(&mut h);
            ck.smoothness.to_bits().hash(&mut h);
            ck.spill.to_bits().hash(&mut h);
        } else {
            false.hash(&mut h);
        }
    }
    chat_msgs.len().hash(&mut h);
    if let Some(last) = chat_msgs.last() {
        last.content.name.hash(&mut h);
        last.content.text.hash(&mut h);
    }
    if let Some(hi) = chat_highlight {
        true.hash(&mut h);
        hi.name.hash(&mut h);
        hi.text.hash(&mut h);
        hi.color.hash(&mut h);
        hi.background.hash(&mut h);
    } else {
        false.hash(&mut h);
    }
    if let Some(al) = twitch_alert {
        true.hash(&mut h);
        al.name.hash(&mut h);
        al.title.hash(&mut h);
        al.text.hash(&mut h);
    } else {
        false.hash(&mut h);
    }
    h.finish()
}

struct OverlayRenderer {
    font_system: FontSystem,
    swash_cache: SwashCache,
    cache: HashMap<u64, (Arc<SourceFrame>, u64)>,
    tick: u64,
}

impl OverlayRenderer {
    fn new() -> Self {
        Self {
            font_system: FontSystem::new(),
            swash_cache: SwashCache::new(),
            cache: HashMap::new(),
            tick: 0,
        }
    }

    fn render_card(
        &mut self,
        lines: &[(String, u32)],
        font_size: f32,
        bg_rgb: u32,
        bg_alpha: u8,
    ) -> Arc<SourceFrame> {
        self.tick = self.tick.wrapping_add(1);
        let mut hasher = DefaultHasher::new();
        lines.hash(&mut hasher);
        font_size.to_bits().hash(&mut hasher);
        bg_rgb.hash(&mut hasher);
        bg_alpha.hash(&mut hasher);
        let key = hasher.finish();
        if let Some((cached, used)) = self.cache.get_mut(&key) {
            *used = self.tick;
            return cached.clone();
        }
        let font_size = font_size.clamp(14.0, 72.0);
        let line_height = (font_size * 1.35).ceil();
        let full_text = lines.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>().join("\n");
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(font_size, line_height));
        buffer.set_size(Some(900.0), None);
        let default_color = lines.first().map_or(0xFFFFFF, |(_, c)| *c);
        let r = ((default_color >> 16) & 0xFF) as u8;
        let g = ((default_color >> 8) & 0xFF) as u8;
        let b = (default_color & 0xFF) as u8;
        let attrs = Attrs::new().family(Family::SansSerif).color(Color::rgb(r, g, b));
        buffer.set_text(if full_text.is_empty() { " " } else { &full_text }, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.font_system, false);

        let mut max_w = 0.0f32;
        let mut line_count = 0usize;
        for run in buffer.layout_runs() {
            max_w = max_w.max(run.line_w);
            line_count += 1;
        }
        let pad = 20u32;
        let width = ((max_w.ceil() as u32) + pad * 2).clamp(140, 960);
        let height = ((line_count.max(1) as u32) * (line_height as u32) + pad * 2).clamp(52, 720);
        let bg_r = ((bg_rgb >> 16) & 0xFF) as u8;
        let bg_g = ((bg_rgb >> 8) & 0xFF) as u8;
        let bg_b = (bg_rgb & 0xFF) as u8;
        let mut bgra = vec![0u8; (width as usize) * (height as usize) * 4];

        // Tarjeta estilo cristal oscuro con esquinas redondeadas (14 px) y borde sutil de 1 px.
        let radius = 14.0f32.min(width as f32 * 0.4).min(height as f32 * 0.4);
        let half_w = width as f32 * 0.5;
        let half_h = height as f32 * 0.5;
        for y in 0..height {
            let py = (y as f32 + 0.5 - half_h).abs() - (half_h - radius);
            for x in 0..width {
                let px = (x as f32 + 0.5 - half_w).abs() - (half_w - radius);
                let dist = (px.max(0.0).hypot(py.max(0.0)) + px.max(py).min(0.0)) - radius;
                if dist > 0.5 {
                    continue;
                }
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                let is_border = dist > -1.25;
                let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
                let (cr, cg, cb, ca) = if is_border {
                    // Borde sutil translúcido claro (efecto glassmorphism).
                    (
                        bg_r.saturating_add(36),
                        bg_g.saturating_add(38),
                        bg_b.saturating_add(46),
                        bg_alpha.saturating_add(20),
                    )
                } else {
                    (bg_r, bg_g, bg_b, bg_alpha)
                };
                bgra[idx] = cb;
                bgra[idx + 1] = cg;
                bgra[idx + 2] = cr;
                bgra[idx + 3] = ((ca as f32) * cov).round() as u8;
            }
        }

        buffer.draw(&mut self.font_system, &mut self.swash_cache, Color::rgb(r, g, b), |x, y, w, h, color| {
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
                    let sa = a as u32;
                    let inv = 255 - sa;
                    bgra[idx] = ((color.b() as u32 * sa + bgra[idx] as u32 * inv) / 255) as u8;
                    bgra[idx + 1] = ((color.g() as u32 * sa + bgra[idx + 1] as u32 * inv) / 255) as u8;
                    bgra[idx + 2] = ((color.r() as u32 * sa + bgra[idx + 2] as u32 * inv) / 255) as u8;
                    bgra[idx + 3] = bgra[idx + 3].max(a);
                }
            }
        });

        let frame = Arc::new(SourceFrame { width, height, bgra });
        if self.cache.len() >= 32
            && let Some(&lru_key) = self.cache.iter().min_by_key(|(_, (_, used))| *used).map(|(k, _)| k)
        {
            self.cache.remove(&lru_key);
        }
        self.cache.insert(key, (frame.clone(), self.tick));
        frame
    }
}

fn run_loop(
    config: Arc<Mutex<Config>>,
    shared: Arc<Shared>,
    encoder_tx: Arc<Mutex<EncoderChannels>>,
    stop: Arc<AtomicBool>,
) {
    let mut sources = SourceManager::new();
    let mut overlays = OverlayRenderer::new();
    let mut scaler = SimdScaler::new();
    let mut masks = MaskCache::new();
    let [default_pw, default_ph] = PREVIEW_SIZE;
    let (default_pw, default_ph) = (default_pw as u32, default_ph as u32);
    let mut fps_window = Instant::now();
    let mut frames_in_window = 0u64;
    let mut last_scene_id: Option<u64> = None;
    let mut last_main: Option<Arc<SourceFrame>> = None;
    let mut last_vert: Option<Arc<SourceFrame>> = None;
    let mut last_main_sig: Option<u64> = None;
    let mut last_vert_sig: Option<u64> = None;
    let mut fade: Option<FadeState> = None;
    let mut buf_pool: Vec<Vec<u8>> = Vec::with_capacity(3);
    let mut last_main_preview = Instant::now() - Duration::from_secs(1);
    let mut last_vert_preview = Instant::now() - Duration::from_secs(1);
    let mut last_config_ver: u64 = 0;
    let mut last_vertical_active: Option<bool> = None;
    let mut last_countdown_sync = Instant::now();
    let mut cached_scenes: Vec<Scene> = Vec::new();
    let mut cached_scene = Scene::new("");
    let mut canvas_w = 1920.0f32;
    let mut canvas_h = 1080.0f32;
    let mut target_fps = 30u32;
    let mut eco_preview = true;
    let mut has_countdown = false;

    while !stop.load(Ordering::Relaxed) {
        let tick_start = Instant::now();
        let vertical_size = *shared.vertical_size.lock();
        let vertical_active = vertical_size.is_some();
        let cur_config_ver = shared.config_version.load(Ordering::Acquire);
        let need_config_reload = cur_config_ver != last_config_ver || last_vertical_active != Some(vertical_active);
        let need_countdown_sync = has_countdown && last_countdown_sync.elapsed() >= Duration::from_millis(250);

        if need_config_reload {
            let cfg = config.lock();
            cached_scenes = cfg.scenes.clone();
            cached_scene = cfg.active_scene().clone();
            canvas_w = cfg.video.width.max(1) as f32;
            canvas_h = cfg.video.height.max(1) as f32;
            target_fps = cfg.video.fps.clamp(15, 60);
            eco_preview = cfg.video.eco_preview;
            has_countdown = cached_scene.sources.iter().any(|s| matches!(s.kind, SourceKind::Countdown(_)));
            drop(cfg);
            sources.sync(&cached_scenes, &cached_scene, vertical_active);
            last_config_ver = cur_config_ver;
            last_vertical_active = Some(vertical_active);
            last_countdown_sync = Instant::now();
        } else if need_countdown_sync {
            sources.sync(&cached_scenes, &cached_scene, vertical_active);
            last_countdown_sync = Instant::now();
        }

        let scene = &cached_scene;
        let (pw, ph) = shared.preview_size_main.lock().unwrap_or((default_pw, default_ph));
        let (vpw, vph) = shared.preview_size_vertical.lock().unwrap_or((VERTICAL_PREVIEW_SIZE[0], VERTICAL_PREVIEW_SIZE[1]));

        // Detecta cambio de escena para lanzar transición (Fade / FadeToBlack / Slide / Swipe).
        if last_scene_id.is_some_and(|prev| prev != scene.id) {
            let transition = shared.transition.lock().clone();
            let duration = transition.duration();
            if !duration.is_zero() {
                fade = Some(FadeState {
                    kind: transition.kind,
                    started: Instant::now(),
                    duration,
                    from_main: last_main.clone(),
                    from_vertical: last_vert.clone(),
                });
            }
            last_main_sig = None;
            last_vert_sig = None;
        }
        last_scene_id = Some(scene.id);

        let show_main = shared.show_main.load(Ordering::Relaxed);
        let show_vertical = vertical_active && shared.show_vertical.load(Ordering::Relaxed);

        let (is_encoding_main, is_encoding_vert) = {
            let st = shared.stats.lock();
            let enc_main = st.recording || st.streaming;
            let enc_vert = st.streaming && vertical_size.is_some();
            (enc_main, enc_vert)
        };
        let (has_main_out, has_vert_out) = {
            let tx = encoder_tx.lock();
            (is_encoding_main && tx.main.is_some(), is_encoding_vert && tx.vertical.is_some())
        };
        let has_output = has_main_out || has_vert_out;
        let has_visible = scene.sources.iter().any(|s| {
            s.layout(Canvas::Main).visible
                || (vertical_size.is_some() && s.layout(Canvas::Vertical).visible)
        });
        if !has_visible && !has_output {
            let cleared_main = shared.preview_main.lock().take().is_some();
            let cleared_vert = shared.preview_vertical.lock().take().is_some();
            if cleared_main || cleared_vert {
                shared.stats.lock().render_fps = 0.0;
                let _ = shared.preview_tx.try_send(());
            }
            shared.in_transition.store(false, Ordering::Relaxed);
            last_main_sig = None;
            last_vert_sig = None;
            std::thread::sleep(Duration::from_millis(50));
            fps_window = Instant::now();
            frames_in_window = 0;
            continue;
        }

        let chat_msgs = shared.chat.lock().clone();
        let chat_highlight = shared.chat_highlight.lock().clone();
        let twitch_alert = shared.twitch_alert.lock().clone();
        let sources_gen = sources.generation();

        let fade_alpha = fade.as_ref().map(|f| {
            let t = f.started.elapsed().as_secs_f32() / f.duration.as_secs_f32().max(0.001);
            t.clamp(0.0, 1.0)
        });
        if fade_alpha.is_some_and(|t| t >= 1.0) {
            fade = None;
        }
        shared.in_transition.store(fade.is_some(), Ordering::Relaxed);

        let mut health = Vec::with_capacity(scene.sources.len());
        let mut native_sizes = HashMap::with_capacity(scene.sources.len());
        let mut updated_meta = false;

        let keep_last_for_transition = !shared.transition.lock().duration().is_zero();

        // Lienzo principal (Horizontal): resolución nativa al grabar/emitir, preview en reposo.
        let mut produced = false;
        if show_main || has_main_out {
            let (out_w, out_h) = if has_main_out {
                (canvas_w as u32, canvas_h as u32)
            } else {
                (pw, ph)
            };
            let main_sig = canvas_fingerprint(
                Canvas::Main,
                out_w,
                out_h,
                canvas_w,
                canvas_h,
                show_main,
                scene,
                sources_gen,
                &chat_msgs,
                chat_highlight.as_ref(),
                twitch_alert.as_ref(),
            );
            let main_dirty = fade.is_some()
                || last_main_sig != Some(main_sig)
                || (has_main_out && last_main.as_ref().is_none_or(|f| f.width != out_w || f.height != out_h));

            if main_dirty {
                let recycled = buf_pool.pop().unwrap_or_default();
                let mut main_buf = compose_canvas(
                    Canvas::Main,
                    out_w,
                    out_h,
                    canvas_w,
                    canvas_h,
                    scene,
                    &sources,
                    &mut overlays,
                    &mut scaler,
                    &mut masks,
                    &chat_msgs,
                    chat_highlight.as_ref(),
                    twitch_alert.as_ref(),
                    Some(&mut health),
                    Some(&mut native_sizes),
                    recycled,
                );
                updated_meta = true;
                if let (Some(f), Some(alpha)) = (&fade, fade_alpha)
                    && let Some(prev) = &f.from_main
                    && prev.width == out_w
                    && prev.height == out_h
                {
                    transitions::apply(&mut main_buf, &prev.bgra, out_w, out_h, f.kind, alpha);
                }

                last_main_sig = Some(main_sig);
                if !has_main_out && !keep_last_for_transition && show_main && (out_w, out_h) == (pw, ph) {
                    // Cero copias: mueve el buffer directamente a GPUI cuando no hay salida ni transición.
                    if let Some(prev) = last_main.take()
                        && let Ok(frame) = Arc::try_unwrap(prev)
                        && buf_pool.len() < 3
                    {
                        buf_pool.push(frame.bgra);
                    }
                    if let Some(render_image) = to_render_image(pw, ph, main_buf) {
                        *shared.preview_main.lock() = Some((render_image, Instant::now()));
                        last_main_preview = Instant::now();
                        produced = true;
                    }
                } else {
                    let main_frame = Arc::new(SourceFrame { width: out_w, height: out_h, bgra: main_buf });
                    if let Some(prev) = last_main.replace(main_frame.clone())
                        && let Ok(frame) = Arc::try_unwrap(prev)
                        && buf_pool.len() < 3
                    {
                        buf_pool.push(frame.bgra);
                    }

                    if has_main_out && let Some(tx) = encoder_tx.lock().main.as_ref() {
                        let _ = tx.try_send(main_frame.clone());
                    }
                    // Durante emisión/grabación, el directo recibe el 100 % de los FPS nativos;
                    // la vista previa de la UI se limita a 30 fps para ahorrar CPU de reescalado/GPU.
                    let preview_due = !has_main_out || last_main_preview.elapsed() >= Duration::from_millis(33);
                    if show_main && preview_due {
                        let preview_buf = if (out_w, out_h) == (pw, ph) {
                            main_frame.bgra.clone()
                        } else {
                            scaler.downscale_bgra(&main_frame.bgra, out_w, out_h, pw, ph)
                        };
                        if let Some(render_image) = to_render_image(pw, ph, preview_buf) {
                            *shared.preview_main.lock() = Some((render_image, Instant::now()));
                            last_main_preview = Instant::now();
                            produced = true;
                        }
                    }
                }
            } else if has_main_out
                && let Some(cached) = &last_main
                && let Some(tx) = encoder_tx.lock().main.as_ref()
            {
                // Sin cambios visuales: reenvía referencia Arc (zero-copy) para mantener FPS estables.
                let _ = tx.try_send(cached.clone());
            }
        }

        // Lienzo vertical (9:16) compartiendo las mismas capturas sin duplicar fuentes.
        if let Some((vw_cfg, vh_cfg)) = vertical_size && (show_vertical || has_vert_out) {
            let (vout_w, vout_h) = if has_vert_out {
                (vw_cfg.max(360), vh_cfg.max(640))
            } else {
                (vpw, vph)
            };
            let vert_sig = canvas_fingerprint(
                Canvas::Vertical,
                vout_w,
                vout_h,
                vw_cfg.max(1) as f32,
                vh_cfg.max(1) as f32,
                show_vertical,
                scene,
                sources_gen,
                &chat_msgs,
                chat_highlight.as_ref(),
                twitch_alert.as_ref(),
            );
            let vert_dirty = fade.is_some()
                || last_vert_sig != Some(vert_sig)
                || (has_vert_out && last_vert.as_ref().is_none_or(|f| f.width != vout_w || f.height != vout_h));

            if vert_dirty {
                let collect_meta = !(show_main || has_main_out);
                let recycled = buf_pool.pop().unwrap_or_default();
                let mut vert_buf = compose_canvas(
                    Canvas::Vertical,
                    vout_w,
                    vout_h,
                    vw_cfg.max(1) as f32,
                    vh_cfg.max(1) as f32,
                    scene,
                    &sources,
                    &mut overlays,
                    &mut scaler,
                    &mut masks,
                    &chat_msgs,
                    chat_highlight.as_ref(),
                    twitch_alert.as_ref(),
                    collect_meta.then_some(&mut health),
                    collect_meta.then_some(&mut native_sizes),
                    recycled,
                );
                if collect_meta {
                    updated_meta = true;
                }
                if let (Some(f), Some(alpha)) = (&fade, fade_alpha)
                    && let Some(prev) = &f.from_vertical
                    && prev.width == vout_w
                    && prev.height == vout_h
                {
                    transitions::apply(&mut vert_buf, &prev.bgra, vout_w, vout_h, f.kind, alpha);
                }

                last_vert_sig = Some(vert_sig);
                if !has_vert_out && !keep_last_for_transition && show_vertical && (vout_w, vout_h) == (vpw, vph) {
                    if let Some(prev) = last_vert.take()
                        && let Ok(frame) = Arc::try_unwrap(prev)
                        && buf_pool.len() < 3
                    {
                        buf_pool.push(frame.bgra);
                    }
                    if let Some(render_image) = to_render_image(vpw, vph, vert_buf) {
                        *shared.preview_vertical.lock() = Some((render_image, Instant::now()));
                        last_vert_preview = Instant::now();
                        produced = true;
                    }
                } else {
                    let vert_frame = Arc::new(SourceFrame { width: vout_w, height: vout_h, bgra: vert_buf });
                    if let Some(prev) = last_vert.replace(vert_frame.clone())
                        && let Ok(frame) = Arc::try_unwrap(prev)
                        && buf_pool.len() < 3
                    {
                        buf_pool.push(frame.bgra);
                    }

                    if has_vert_out && let Some(tx) = encoder_tx.lock().vertical.as_ref() {
                        let _ = tx.try_send(vert_frame.clone());
                    }
                    let preview_due = !has_vert_out || last_vert_preview.elapsed() >= Duration::from_millis(33);
                    if show_vertical && preview_due {
                        let preview_buf = if (vout_w, vout_h) == (vpw, vph) {
                            vert_frame.bgra.clone()
                        } else {
                            scaler.downscale_bgra(&vert_frame.bgra, vout_w, vout_h, vpw, vph)
                        };
                        if let Some(render_image) = to_render_image(vpw, vph, preview_buf) {
                            *shared.preview_vertical.lock() = Some((render_image, Instant::now()));
                            last_vert_preview = Instant::now();
                            produced = true;
                        }
                    }
                }
            } else if has_vert_out
                && let Some(cached) = &last_vert
                && let Some(tx) = encoder_tx.lock().vertical.as_ref()
            {
                let _ = tx.try_send(cached.clone());
            }
        }

        if updated_meta {
            *shared.native_sizes.lock() = native_sizes;
            *shared.health.lock() = health;
        }

        if produced {
            shared.preview_frames.fetch_add(1, Ordering::Relaxed);
            let _ = shared.preview_tx.try_send(());
        }

        frames_in_window += 1;
        let elapsed = fps_window.elapsed().as_secs_f32();
        if elapsed >= 1.0 {
            shared.stats.lock().render_fps = frames_in_window as f32 / elapsed;
            frames_in_window = 0;
            fps_window = Instant::now();
        }

        // En reposo (sin grabar ni emitir), el modo ahorro limita la preview a 30 fps.
        let effective_fps = if !has_output && eco_preview && target_fps > 30 {
            30
        } else {
            target_fps
        };
        let frame_budget = Duration::from_secs_f64(1.0 / f64::from(effective_fps));
        if let Some(remaining) = frame_budget.checked_sub(tick_start.elapsed()) {
            std::thread::sleep(remaining);
        }
    }

    sources.shutdown();
}

/// Escalador BGRA acelerado por SIMD (AVX2 / SSE4.1 / NEON) con buffer
/// reutilizable para evitar alocaciones por frame.
///
/// Sigue la misma estrategia de calidad que OBS Studio:
/// - **Area (`FilterType::Box`)** en reducciones fuertes (> 1.6×): promedia
///   exactamente los píxeles origen evitando aliasing, moiré y trazos rotos en texto.
/// - **Bicubic (`FilterType::CatmullRom`)** en escalados moderados (≤ 1.6×, p. ej.
///   1080p → 720p o ventanas redimensionadas): máxima nitidez sin halos artificiales.
struct SimdScaler {
    resizer: Resizer,
    scratch: Vec<u8>,
}

impl SimdScaler {
    fn new() -> Self {
        Self { resizer: Resizer::new(), scratch: Vec::new() }
    }

    fn select_alg(scale_down_x: f64, scale_down_y: f64) -> ResizeAlg {
        if scale_down_x.max(scale_down_y) > 1.6 {
            ResizeAlg::Convolution(FilterType::Box)
        } else {
            ResizeAlg::Convolution(FilterType::CatmullRom)
        }
    }

    /// Escala una sub-región recortada (`crop_left..crop_left+crop_w`, ...) de `src`
    /// al tamaño `(dst_w, dst_h)` dentro del buffer scratch reutilizable.
    #[allow(clippy::too_many_arguments)]
    fn resize_crop_into_scratch(
        &mut self,
        src: &SourceFrame,
        crop_left: f64,
        crop_top: f64,
        crop_w: f64,
        crop_h: f64,
        dst_w: u32,
        dst_h: u32,
        use_alpha: bool,
    ) -> Option<&[u8]> {
        if src.width == 0 || src.height == 0 || dst_w == 0 || dst_h == 0 {
            return None;
        }
        let max_w = f64::from(src.width);
        let max_h = f64::from(src.height);
        let left = crop_left.clamp(0.0, (max_w - 1.0).max(0.0));
        let top = crop_top.clamp(0.0, (max_h - 1.0).max(0.0));
        let cw = crop_w.clamp(1e-3, (max_w - left).max(1e-3));
        let ch = crop_h.clamp(1e-3, (max_h - top).max(1e-3));
        if left + cw > max_w + 1e-6 || top + ch > max_h + 1e-6 {
            return None;
        }

        let need = (dst_w as usize).checked_mul(dst_h as usize)?.checked_mul(4)?;
        if self.scratch.len() < need {
            self.scratch.resize(need, 0);
        }

        let src_img = ImageRef::new(src.width, src.height, &src.bgra, PixelType::U8x4).ok()?;
        let mut dst_img =
            Image::from_slice_u8(dst_w, dst_h, &mut self.scratch[..need], PixelType::U8x4).ok()?;

        let scale_down_x = cw / f64::from(dst_w);
        let scale_down_y = ch / f64::from(dst_h);
        let opts = ResizeOptions::new()
            .resize_alg(Self::select_alg(scale_down_x, scale_down_y))
            .crop(left, top, cw.min(max_w - left), ch.min(max_h - top))
            .use_alpha(use_alpha);

        self.resizer.resize(&src_img, &mut dst_img, &opts).ok()?;
        Some(&self.scratch[..need])
    }

    /// Reduce un lienzo completo BGRA para la vista previa usando filtro Area (Box) SIMD.
    fn downscale_bgra(
        &mut self,
        src: &[u8],
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> Vec<u8> {
        let mut dst = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
        if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
            return dst;
        }
        let Ok(src_img) = ImageRef::new(src_w, src_h, src, PixelType::U8x4) else {
            return dst;
        };
        let Ok(mut dst_img) = Image::from_slice_u8(dst_w, dst_h, &mut dst, PixelType::U8x4) else {
            return dst;
        };
        let scale_x = f64::from(src_w) / f64::from(dst_w);
        let scale_y = f64::from(src_h) / f64::from(dst_h);
        let opts = ResizeOptions::new()
            .resize_alg(Self::select_alg(scale_x, scale_y))
            .use_alpha(false);
        let _ = self.resizer.resize(&src_img, &mut dst_img, &opts);
        dst
    }
}

fn to_render_image(width: u32, height: u32, bgra: Vec<u8>) -> Option<Arc<gpui_kit::RenderImage>> {
    let image = image::RgbaImage::from_raw(width, height, bgra)?;
    let frames = std::iter::once(image::Frame::new(image)).collect::<smallvec::SmallVec<[_; 1]>>();
    Some(Arc::new(gpui_kit::RenderImage::new(frames)))
}

#[allow(clippy::too_many_arguments)]
fn compose_canvas(
    canvas_kind: Canvas,
    out_w: u32,
    out_h: u32,
    canvas_w: f32,
    canvas_h: f32,
    scene: &Scene,
    sources: &SourceManager,
    overlays: &mut OverlayRenderer,
    scaler: &mut SimdScaler,
    masks: &mut MaskCache,
    chat_msgs: &[ChatMessage],
    chat_highlight: Option<&ChatHighlight>,
    twitch_alert: Option<&TwitchAlert>,
    mut health: Option<&mut Vec<(u64, FrameHealth)>>,
    mut native_sizes: Option<&mut HashMap<u64, (f32, f32)>>,
    mut canvas: Vec<u8>,
) -> Vec<u8> {
    let need = (out_w as usize) * (out_h as usize) * 4;
    if canvas.len() != need {
        canvas.resize(need, 0);
    }
    let scale_x = out_w as f32 / canvas_w;
    let scale_y = out_h as f32 / canvas_h;

    // Si la primera capa visible cubre el 100 % del lienzo de forma opaca y sin
    // filtros, evitamos la pasada previa de limpieza alpha = 255 sobre todo el buffer.
    let first_covers_full = scene
        .sources
        .iter()
        .find(|s| s.layout(canvas_kind).visible && s.opacity >= 0.999)
        .is_some_and(|s| {
            let opaque_kind = matches!(
                s.kind,
                SourceKind::Display { .. }
                    | SourceKind::Window { .. }
                    | SourceKind::Camera { .. }
                    | SourceKind::Video { .. }
                    | SourceKind::Color { .. }
            );
            if !opaque_kind || !PreparedFilters::from_effects(&s.effects, scale_x.min(scale_y)).is_identity() {
                return false;
            }
            let l = s.layout(canvas_kind);
            let rx = l.x * scale_x;
            let ry = l.y * scale_y;
            let rw = l.w * scale_x;
            let rh = l.h * scale_y;
            if rx > 0.0 || ry > 0.0 || rx + rw < out_w as f32 || ry + rh < out_h as f32 {
                return false;
            }
            if matches!(s.kind, SourceKind::Color { .. }) {
                return true;
            }
            sources.frame(s.id).is_some_and(|(frame, _)| {
                let native = (frame.width.max(1) as f32, frame.height.max(1) as f32);
                let crop = l.crop.clamped(native);
                let (fitted, _) = contain((rx, ry, rw, rh), crop.visible(native));
                fitted.0 <= 0.0
                    && fitted.1 <= 0.0
                    && fitted.0 + fitted.2 >= out_w as f32
                    && fitted.1 + fitted.3 >= out_h as f32
            })
        });
    if !first_covers_full {
        for px in canvas.chunks_exact_mut(4) {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
            px[3] = 255;
        }
    }

    for source in &scene.sources {
        let layout = source.layout(canvas_kind);
        if !layout.visible {
            continue;
        }
        let rect = (layout.x * scale_x, layout.y * scale_y, layout.w * scale_x, layout.h * scale_y);
        let opacity = source.opacity.clamp(0.0, 1.0);
        if opacity <= 0.001 {
            continue;
        }

        // Overlays dinámicos (Chat destacado, Feed de chat y Alertas de Twitch).
        match &source.kind {
            SourceKind::Chat(_) => {
                if let Some(hi) = chat_highlight {
                    let lines = vec![(format!("{}: {}", hi.name, hi.text), hi.color)];
                    let bg = hi.background.unwrap_or(0x16181F);
                    let card = overlays.render_card(&lines, 24.0, bg, 220);
                    let no_fx = PreparedFilters::from_effects(&Effects::default(), 1.0);
                    blit_bgra(&mut canvas, out_w, out_h, &card, rect, [0.0, 0.0, 1.0, 1.0], opacity, &no_fx, false, scaler, masks);
                }
                continue;
            }
            SourceKind::ChatFeed(feed) => {
                let recent: Vec<(String, u32)> = chat_msgs
                    .iter()
                    .rev()
                    .filter(|m| feed.platforms.includes(m.platform))
                    .take(8)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .map(|m| (format!("{}: {}", m.content.name, m.content.text), 0xE6E8EE))
                    .collect();
                if !recent.is_empty() {
                    let card = overlays.render_card(&recent, feed.size, 0x101218, 195);
                    let no_fx = PreparedFilters::from_effects(&Effects::default(), 1.0);
                    blit_bgra(&mut canvas, out_w, out_h, &card, rect, [0.0, 0.0, 1.0, 1.0], opacity, &no_fx, false, scaler, masks);
                }
                continue;
            }
            SourceKind::TwitchAlerts(_) => {
                if let Some(alert) = twitch_alert {
                    let mut lines = vec![(format!("{} — {}", alert.name, alert.title), 0xFFFFFF)];
                    if !alert.text.is_empty() {
                        lines.push((alert.text.clone(), 0xE6E8EE));
                    }
                    let card = overlays.render_card(&lines, 26.0, 0x5B2ECC, 230);
                    let no_fx = PreparedFilters::from_effects(&Effects::default(), 1.0);
                    blit_bgra(&mut canvas, out_w, out_h, &card, rect, [0.0, 0.0, 1.0, 1.0], opacity, &no_fx, false, scaler, masks);
                }
                continue;
            }
            _ => {}
        }

        let Some((frame, at)) = sources.frame(source.id) else {
            if let Some(h) = health.as_deref_mut() {
                h.push((source.id, FrameHealth::Missing));
            }
            continue;
        };
        let live_source = matches!(
            source.kind,
            SourceKind::Display { .. }
                | SourceKind::Window { .. }
                | SourceKind::Camera { .. }
                | SourceKind::Video { .. }
        );
        let ok = !live_source || at.elapsed().as_secs() < 5;
        if let Some(h) = health.as_deref_mut() {
            h.push((source.id, if ok { FrameHealth::Ok } else { FrameHealth::Missing }));
        }

        let native = (frame.width.max(1) as f32, frame.height.max(1) as f32);
        if let Some(sizes) = native_sizes.as_deref_mut() {
            sizes.insert(source.id, native);
        }

        let (dst_rect, uv) = if matches!(source.kind, SourceKind::Color { .. }) {
            (rect, [0.0, 0.0, 1.0, 1.0])
        } else {
            let crop = layout.crop.clamped(native);
            let (fitted, _) = contain(rect, crop.visible(native));
            (fitted, crop.uv(native))
        };
        let source_opaque = matches!(
            source.kind,
            SourceKind::Display { .. }
                | SourceKind::Window { .. }
                | SourceKind::Camera { .. }
                | SourceKind::Video { .. }
                | SourceKind::Color { .. }
        );
        let fx = PreparedFilters::from_effects(&source.effects, scale_x.min(scale_y));
        blit_bgra(&mut canvas, out_w, out_h, &frame, dst_rect, uv, opacity, &fx, source_opaque, scaler, masks);
    }

    canvas
}

/// Copia y mezcla (alpha blend) una región recortada de `src` sobre `dst` en BGRA,
/// usando escalado SIMD de alta calidad (Area/Bicubic) cuando cambia el tamaño y
/// aplicando filtros de `PreparedFilters` (chroma key, máscara SDF y borde).
#[allow(clippy::too_many_arguments)]
fn blit_bgra(
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    src: &SourceFrame,
    rect: (f32, f32, f32, f32),
    uv: [f32; 4],
    opacity: f32,
    filters: &PreparedFilters,
    source_opaque: bool,
    scaler: &mut SimdScaler,
    masks: &mut MaskCache,
) {
    let (rx, ry, rw, rh) = rect;
    if rw < 1.0 || rh < 1.0 || src.width == 0 || src.height == 0 {
        return;
    }
    let x0 = rx.floor().max(0.0) as i32;
    let y0 = ry.floor().max(0.0) as i32;
    let x1 = (rx + rw).ceil().min(dst_w as f32) as i32;
    let y1 = (ry + rh).ceil().min(dst_h as f32) as i32;
    if x0 >= x1 || y0 >= y1 {
        return;
    }

    let (u0, v0, u1, v1) = (uv[0], uv[1], uv[2], uv[3]);
    let du = (u1 - u0) * (src.width as f32) / rw;
    let dv = (v1 - v0) * (src.height as f32) / rh;
    let src_u_start = u0 * (src.width as f32);
    let src_v_start = v0 * (src.height as f32);
    let op_u32 = (opacity * 255.0).round() as u32;
    let opaque_layer = op_u32 >= 255;
    let no_filters = filters.is_identity();

    let span_w = (x1 - x0) as usize;
    let span_h = (y1 - y0) as usize;
    let dst_stride = (dst_w as usize) * 4;
    let is_unit_scale = (du - 1.0).abs() < 1e-4 && (dv - 1.0).abs() < 1e-4;
    let cached_mask = (!no_filters && filters.has_mask_or_border())
        .then(|| masks.get_or_build(filters, span_w, span_h, x0 as f32 - rx, y0 as f32 - ry, rw, rh));

    // Si la fuente requiere escalado, pre-escalamos la sub-región visible con SIMD
    // (Area / Bicubic Catmull-Rom) en el buffer scratch reutilizable. Así tanto
    // pantallas/ventanas opacas como capas con máscara/alpha/chroma mantienen texto nítido.
    let need_scale = !is_unit_scale && src.width > 1 && src.height > 1 && span_w >= 2 && span_h >= 2;
    if need_scale {
        let crop_left = f64::from(src_u_start) + f64::from(x0 as f32 - rx) * f64::from(du);
        let crop_top = f64::from(src_v_start) + f64::from(y0 as f32 - ry) * f64::from(dv);
        let crop_w = (span_w as f64) * f64::from(du);
        let crop_h = (span_h as f64) * f64::from(dv);

        if let Some(scaled) = scaler.resize_crop_into_scratch(
            src,
            crop_left,
            crop_top,
            crop_w,
            crop_h,
            span_w as u32,
            span_h as u32,
            !source_opaque,
        ) {
            let scaled_stride = span_w * 4;
            let fast_opaque = no_filters && opaque_layer && source_opaque;
            for (row_idx, dy) in (y0..y1).enumerate() {
                let s_row = &scaled[row_idx * scaled_stride..(row_idx + 1) * scaled_stride];
                let dst_row_off = (dy as usize) * dst_stride + (x0 as usize) * 4;
                let dst_row = &mut dst[dst_row_off..dst_row_off + scaled_stride];

                if fast_opaque {
                    // Una sola pasada de escritura en RAM (copia BGRA + garantiza alpha = 255 para XR24).
                    for (d_px, s_px) in dst_row.chunks_exact_mut(4).zip(s_row.chunks_exact(4)) {
                        d_px[0] = s_px[0];
                        d_px[1] = s_px[1];
                        d_px[2] = s_px[2];
                        d_px[3] = 255;
                    }
                    continue;
                }

                let mask_row = cached_mask.as_deref().map(|m| &m.data[row_idx * span_w..(row_idx + 1) * span_w]);
                for (i, s_px) in s_row.chunks_exact(4).enumerate() {
                    let d = i * 4;
                    let (mut sb, mut sg, mut sr, mut sa) =
                        (s_px[0], s_px[1], s_px[2], if source_opaque { 255 } else { s_px[3] });
                    if !no_filters {
                        let (mask_cov, is_border) = mask_row.map_or((255, false), |r| (r[i][0], r[i][1] != 0));
                        if mask_cov == 0 {
                            continue;
                        }
                        if is_border {
                            sb = filters.border_b;
                            sg = filters.border_g;
                            sr = filters.border_r;
                            sa = mask_cov;
                        } else {
                            if let Some(chroma) = &filters.chroma {
                                (sb, sg, sr, sa) = chroma.apply(sb, sg, sr, sa);
                            }
                            sa = ((sa as u32 * mask_cov as u32) / 255) as u8;
                        }
                    }
                    if sa == 0 {
                        continue;
                    }
                    let a = if opaque_layer { sa as u32 } else { (sa as u32 * op_u32) / 255 };
                    if a >= 255 {
                        dst_row[d] = sb;
                        dst_row[d + 1] = sg;
                        dst_row[d + 2] = sr;
                        dst_row[d + 3] = 255;
                    } else if a > 0 {
                        let inv = 255 - a;
                        dst_row[d] = ((sb as u32 * a + dst_row[d] as u32 * inv) / 255) as u8;
                        dst_row[d + 1] = ((sg as u32 * a + dst_row[d + 1] as u32 * inv) / 255) as u8;
                        dst_row[d + 2] = ((sr as u32 * a + dst_row[d + 2] as u32 * inv) / 255) as u8;
                        dst_row[d + 3] = 255;
                    }
                }
            }
            return;
        }
    }

    // Ruta 1:1 (o fuentes sólidas 1×1 como SourceKind::Color): sin escalado.
    let max_sx = src.width - 1;
    let max_sy = src.height - 1;
    let mut sx_table = Vec::with_capacity(span_w);
    for dx in x0..x1 {
        let sx = (src_u_start + ((dx as f32 + 0.5) - rx) * du) as i32;
        sx_table.push((sx.clamp(0, max_sx as i32) as usize) * 4);
    }

    let src_stride = (src.width as usize) * 4;
    let start_sx_off = sx_table[0];
    let fast_row_copy =
        no_filters && is_unit_scale && opaque_layer && source_opaque && start_sx_off + span_w * 4 <= src_stride;
    let fast_fill_opaque = !fast_row_copy && no_filters && opaque_layer && source_opaque;

    for (row_idx, dy) in (y0..y1).enumerate() {
        let sy = (src_v_start + ((dy as f32 + 0.5) - ry) * dv) as i32;
        let src_row_off = (sy.clamp(0, max_sy as i32) as usize) * src_stride;
        let dst_row_off = (dy as usize) * dst_stride + (x0 as usize) * 4;
        let src_row = &src.bgra[src_row_off..src_row_off + src_stride];
        let dst_row = &mut dst[dst_row_off..dst_row_off + span_w * 4];

        if fast_row_copy {
            let s_slice = &src_row[start_sx_off..start_sx_off + span_w * 4];
            for (d_px, s_px) in dst_row.chunks_exact_mut(4).zip(s_slice.chunks_exact(4)) {
                d_px[0] = s_px[0];
                d_px[1] = s_px[1];
                d_px[2] = s_px[2];
                d_px[3] = 255;
            }
            continue;
        }
        if fast_fill_opaque {
            for (d_px, &sx_off) in dst_row.chunks_exact_mut(4).zip(&sx_table) {
                d_px[0] = src_row[sx_off];
                d_px[1] = src_row[sx_off + 1];
                d_px[2] = src_row[sx_off + 2];
                d_px[3] = 255;
            }
            continue;
        }

        let mask_row = cached_mask.as_deref().map(|m| &m.data[row_idx * span_w..(row_idx + 1) * span_w]);
        for (i, &sx_off) in sx_table.iter().enumerate() {
            let d = i * 4;
            let (mut sb, mut sg, mut sr, mut sa) = (
                src_row[sx_off],
                src_row[sx_off + 1],
                src_row[sx_off + 2],
                if source_opaque { 255 } else { src_row[sx_off + 3] },
            );
            if !no_filters {
                let (mask_cov, is_border) = mask_row.map_or((255, false), |r| (r[i][0], r[i][1] != 0));
                if mask_cov == 0 {
                    continue;
                }
                if is_border {
                    sb = filters.border_b;
                    sg = filters.border_g;
                    sr = filters.border_r;
                    sa = mask_cov;
                } else {
                    if let Some(chroma) = &filters.chroma {
                        (sb, sg, sr, sa) = chroma.apply(sb, sg, sr, sa);
                    }
                    sa = ((sa as u32 * mask_cov as u32) / 255) as u8;
                }
            }
            if sa == 0 {
                continue;
            }
            let a = if opaque_layer { sa as u32 } else { (sa as u32 * op_u32) / 255 };
            if a >= 255 {
                dst_row[d] = sb;
                dst_row[d + 1] = sg;
                dst_row[d + 2] = sr;
                dst_row[d + 3] = 255;
            } else if a > 0 {
                let inv = 255 - a;
                dst_row[d] = ((sb as u32 * a + dst_row[d] as u32 * inv) / 255) as u8;
                dst_row[d + 1] = ((sg as u32 * a + dst_row[d + 1] as u32 * inv) / 255) as u8;
                dst_row[d + 2] = ((sr as u32 * a + dst_row[d + 2] as u32 * inv) / 255) as u8;
                dst_row[d + 3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_panel_keeps_its_border_and_exposes_the_canvas_at_corners() {
        use crate::config::{BackgroundMode, BackgroundStyle, Mask, Source};

        let mut panel = Source::new("Panel", SourceKind::Color { rgb: 0x201D20 }, (64, 64));
        panel.background = Some(BackgroundStyle { mode: BackgroundMode::Solid, ..BackgroundStyle::default() });
        panel.effects = Effects { mask: Mask::Rounded, radius: 14., border_width: 2., border_rgb: 0x92745D, ..Effects::default() };
        let mut scene = Scene::new("Test");
        scene.sources.push(panel);
        let mut sources = SourceManager::new();
        sources.sync(std::slice::from_ref(&scene), &scene, false);

        let canvas = compose_canvas(
            Canvas::Main, 64, 64, 64., 64., &scene, &sources, &mut OverlayRenderer::new(),
            &mut SimdScaler::new(), &mut MaskCache::new(), &[], None, None, None, None, Vec::new(),
        );
        let pixel = |x: usize, y: usize| {
            let offset = (y * 64 + x) * 4;
            &canvas[offset..offset + 4]
        };
        assert_eq!(pixel(0, 0), [0, 0, 0, 255]);
        assert_eq!(pixel(32, 0), [0x5D, 0x74, 0x92, 255]);
        assert_eq!(pixel(32, 32), [0x20, 0x1D, 0x20, 255]);
    }

    #[test]
    fn blit_composes_opaque_and_semi_transparent_layers() {
        let mut canvas = vec![0u8; 4 * 4 * 4];
        for px in canvas.chunks_exact_mut(4) {
            px[3] = 255;
        }
        let mut scaler = SimdScaler::new();
        let mut masks = MaskCache::new();
        let no_fx = PreparedFilters::from_effects(&Effects::default(), 1.0);
        let red = SourceFrame { width: 1, height: 1, bgra: vec![0, 0, 255, 255] };
        blit_bgra(&mut canvas, 4, 4, &red, (0.0, 0.0, 4.0, 4.0), [0.0, 0.0, 1.0, 1.0], 1.0, &no_fx, true, &mut scaler, &mut masks);
        assert_eq!(&canvas[0..4], &[0, 0, 255, 255]);

        let blue_half = SourceFrame { width: 1, height: 1, bgra: vec![255, 0, 0, 255] };
        blit_bgra(&mut canvas, 4, 4, &blue_half, (0.0, 0.0, 2.0, 2.0), [0.0, 0.0, 1.0, 1.0], 0.5, &no_fx, false, &mut scaler, &mut masks);
        assert!(canvas[0] > 100 && canvas[2] > 100);
        assert_eq!(&canvas[8..12], &[0, 0, 255, 255]);
    }

    #[test]
    fn simd_downscale_preserves_thin_1px_strokes_instead_of_dropping_them() {
        // Patrón alterno de líneas blancas de 1 px sobre negro (8×8 -> 4×4).
        // Nearest-neighbor descartaría el 100% de las líneas impares (todo negro);
        // Area/Box promedia cada bloque 2×2 preservando los trazos de texto.
        let mut bgra = vec![0u8; 8 * 8 * 4];
        for y in 0..8 {
            for x in 0..8 {
                let off = (y * 8 + x) * 4;
                let v = if x % 2 == 1 { 255 } else { 0 };
                bgra[off] = v;
                bgra[off + 1] = v;
                bgra[off + 2] = v;
                bgra[off + 3] = 255;
            }
        }
        let src = SourceFrame { width: 8, height: 8, bgra };
        let mut canvas = vec![0u8; 4 * 4 * 4];
        let mut scaler = SimdScaler::new();
        let mut masks = MaskCache::new();
        let no_fx = PreparedFilters::from_effects(&Effects::default(), 1.0);
        blit_bgra(&mut canvas, 4, 4, &src, (0.0, 0.0, 4.0, 4.0), [0.0, 0.0, 1.0, 1.0], 1.0, &no_fx, true, &mut scaler, &mut masks);

        // Todos los píxeles deben reflejar el promedio (~128) y alpha opaco 255.
        for px in canvas.chunks_exact(4) {
            assert!(px[0] > 80 && px[0] < 180, "trazo de 1px perdido o saturado: {:?}", px);
            assert_eq!(px[3], 255);
        }
    }

    #[test]
    fn canvas_fingerprint_detects_generation_and_opacity_changes() {
        let mut scene = Scene::new("Test");
        let s1 = canvas_fingerprint(Canvas::Main, 1280, 720, 1920.0, 1080.0, true, &scene, 1, &[], None, None);
        let s2 = canvas_fingerprint(Canvas::Main, 1280, 720, 1920.0, 1080.0, true, &scene, 1, &[], None, None);
        let s3 = canvas_fingerprint(Canvas::Main, 1280, 720, 1920.0, 1080.0, true, &scene, 2, &[], None, None);
        assert_eq!(s1, s2);
        assert_ne!(s1, s3);

        scene.id += 1;
        let s4 = canvas_fingerprint(Canvas::Main, 1280, 720, 1920.0, 1080.0, true, &scene, 1, &[], None, None);
        assert_ne!(s1, s4);
    }
}

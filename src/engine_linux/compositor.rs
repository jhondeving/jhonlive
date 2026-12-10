//! Compositor multi-fuente nativo para Linux con soporte de doble lienzo
//! (Horizontal 16:9 y Vertical 9:16), transiciones suaves (Fade) y overlays
//! de chat y alertas de Twitch.

use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cosmic_text::{Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache};
use parking_lot::Mutex;

use super::core::{EncoderChannels, FrameHealth, Shared};
use super::sources::{SourceFrame, SourceManager};
use crate::config::{
    Canvas, ChatHighlight, ChatMessage, Config, Countdown, Scene, SourceKind, TransitionKind,
    TwitchAlert, contain,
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
    from_main: Option<Vec<u8>>,
    from_vertical: Option<Vec<u8>>,
}

struct OverlayRenderer {
    font_system: FontSystem,
    swash_cache: SwashCache,
}

impl OverlayRenderer {
    fn new() -> Self {
        Self { font_system: FontSystem::new(), swash_cache: SwashCache::new() }
    }

    fn render_card(&mut self, lines: &[(String, u32)], font_size: f32, bg_rgb: u32, bg_alpha: u8) -> SourceFrame {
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

        SourceFrame { width, height, bgra }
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
    let [pw, ph] = PREVIEW_SIZE;
    let (pw, ph) = (pw as u32, ph as u32);
    let mut fps_window = Instant::now();
    let mut frames_in_window = 0u64;
    let mut last_scene_id: Option<u64> = None;
    let mut last_main_buf: Option<Vec<u8>> = None;
    let mut last_vert_buf: Option<Vec<u8>> = None;
    let mut fade: Option<FadeState> = None;

    while !stop.load(Ordering::Relaxed) {
        let tick_start = Instant::now();
        let (scenes, scene, canvas_w, canvas_h, target_fps) = {
            let cfg = config.lock();
            (
                cfg.scenes.clone(),
                cfg.active_scene().clone(),
                cfg.video.width.max(1) as f32,
                cfg.video.height.max(1) as f32,
                cfg.video.fps.clamp(15, 60),
            )
        };

        // Detecta cambio de escena para lanzar transición (Fade / FadeToBlack).
        if last_scene_id.is_some_and(|prev| prev != scene.id) {
            let transition = shared.transition.lock().clone();
            let duration = transition.duration();
            if !duration.is_zero() {
                fade = Some(FadeState {
                    kind: transition.kind,
                    started: Instant::now(),
                    duration,
                    from_main: last_main_buf.clone(),
                    from_vertical: last_vert_buf.clone(),
                });
            }
        }
        last_scene_id = Some(scene.id);

        let vertical_size = *shared.vertical_size.lock();
        let show_main = shared.show_main.load(Ordering::Relaxed);
        let show_vertical = vertical_size.is_some() && shared.show_vertical.load(Ordering::Relaxed);

        sources.sync(&scenes, &scene, vertical_size.is_some());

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
            std::thread::sleep(Duration::from_millis(50));
            fps_window = Instant::now();
            frames_in_window = 0;
            continue;
        }

        let chat_msgs = shared.chat.lock().clone();
        let chat_highlight = shared.chat_highlight.lock().clone();
        let twitch_alert = shared.twitch_alert.lock().clone();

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

        // Lienzo principal (Horizontal): resolución nativa al grabar/emitir, preview en reposo.
        let mut produced = false;
        if show_main || has_main_out {
            let (out_w, out_h) = if has_main_out {
                (canvas_w as u32, canvas_h as u32)
            } else {
                (pw, ph)
            };
            let mut main_buf = compose_canvas(
                Canvas::Main,
                out_w,
                out_h,
                canvas_w,
                canvas_h,
                &scene,
                &sources,
                &mut overlays,
                &chat_msgs,
                chat_highlight.as_ref(),
                twitch_alert.as_ref(),
                Some(&mut health),
                Some(&mut native_sizes),
            );
            if let (Some(f), Some(alpha)) = (&fade, fade_alpha)
                && let Some(prev) = &f.from_main
            {
                apply_transition(&mut main_buf, prev, f.kind, alpha);
            }
            last_main_buf = Some(main_buf.clone());

            if has_main_out && let Some(tx) = encoder_tx.lock().main.as_ref() {
                let encoded_frame = Arc::new(SourceFrame { width: out_w, height: out_h, bgra: main_buf.clone() });
                let _ = tx.try_send(encoded_frame);
            }
            if show_main {
                let preview_buf = if (out_w, out_h) == (pw, ph) {
                    main_buf
                } else {
                    downscale_bgra(&main_buf, out_w, out_h, pw, ph)
                };
                if let Some(render_image) = to_render_image(pw, ph, preview_buf) {
                    *shared.preview_main.lock() = Some((render_image, Instant::now()));
                    produced = true;
                }
            }
        }

        // Lienzo vertical (9:16) compartiendo las mismas capturas sin duplicar fuentes.
        if let Some((vw_cfg, vh_cfg)) = vertical_size && (show_vertical || has_vert_out) {
            let [vpw, vph] = VERTICAL_PREVIEW_SIZE;
            let (vout_w, vout_h) = if has_vert_out {
                (vw_cfg.max(360), vh_cfg.max(640))
            } else {
                (vpw, vph)
            };
            let collect_meta = !(show_main || has_main_out);
            let mut vert_buf = compose_canvas(
                Canvas::Vertical,
                vout_w,
                vout_h,
                vw_cfg.max(1) as f32,
                vh_cfg.max(1) as f32,
                &scene,
                &sources,
                &mut overlays,
                &chat_msgs,
                chat_highlight.as_ref(),
                twitch_alert.as_ref(),
                collect_meta.then_some(&mut health),
                collect_meta.then_some(&mut native_sizes),
            );
            if let (Some(f), Some(alpha)) = (&fade, fade_alpha)
                && let Some(prev) = &f.from_vertical
            {
                apply_transition(&mut vert_buf, prev, f.kind, alpha);
            }
            last_vert_buf = Some(vert_buf.clone());

            if has_vert_out && let Some(tx) = encoder_tx.lock().vertical.as_ref() {
                let encoded_frame = Arc::new(SourceFrame { width: vout_w, height: vout_h, bgra: vert_buf.clone() });
                let _ = tx.try_send(encoded_frame);
            }
            if show_vertical {
                let preview_buf = if (vout_w, vout_h) == (vpw, vph) {
                    vert_buf
                } else {
                    downscale_bgra(&vert_buf, vout_w, vout_h, vpw, vph)
                };
                if let Some(render_image) = to_render_image(vpw, vph, preview_buf) {
                    *shared.preview_vertical.lock() = Some((render_image, Instant::now()));
                    produced = true;
                }
            }
        }

        *shared.native_sizes.lock() = native_sizes;
        *shared.health.lock() = health;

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

        let frame_budget = Duration::from_secs_f64(1.0 / f64::from(target_fps));
        if let Some(remaining) = frame_budget.checked_sub(tick_start.elapsed()) {
            std::thread::sleep(remaining);
        }
    }

    sources.shutdown();
}

fn apply_transition(dst: &mut [u8], prev: &[u8], kind: TransitionKind, progress: f32) {
    if dst.len() != prev.len() {
        return;
    }
    match kind {
        TransitionKind::Cut => {}
        TransitionKind::Fade => {
            let a = (progress * 255.0).round() as u32;
            let inv = 255 - a;
            for (d, &p) in dst.iter_mut().zip(prev.iter()) {
                *d = ((*d as u32 * a + p as u32 * inv) / 255) as u8;
            }
        }
        TransitionKind::FadeToBlack => {
            if progress < 0.5 {
                let k = ((1.0 - progress * 2.0) * 255.0).round() as u32;
                for (d, p) in dst.chunks_exact_mut(4).zip(prev.chunks_exact(4)) {
                    d[0] = ((p[0] as u32 * k) / 255) as u8;
                    d[1] = ((p[1] as u32 * k) / 255) as u8;
                    d[2] = ((p[2] as u32 * k) / 255) as u8;
                    d[3] = 255;
                }
            } else {
                let k = (((progress - 0.5) * 2.0) * 255.0).round() as u32;
                for d in dst.chunks_exact_mut(4) {
                    d[0] = ((d[0] as u32 * k) / 255) as u8;
                    d[1] = ((d[1] as u32 * k) / 255) as u8;
                    d[2] = ((d[2] as u32 * k) / 255) as u8;
                    d[3] = 255;
                }
            }
        }
    }
}

fn downscale_bgra(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let mut dst = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    let sx_table: Vec<usize> = (0..dst_w)
        .map(|x| (((x as u64 * src_w as u64) / dst_w as u64) as usize) * 4)
        .collect();
    let src_stride = (src_w as usize) * 4;
    let dst_stride = (dst_w as usize) * 4;
    for y in 0..dst_h {
        let sy = ((y as u64 * src_h as u64) / dst_h as u64) as usize;
        let srow = &src[sy * src_stride..(sy + 1) * src_stride];
        let drow = &mut dst[y as usize * dst_stride..(y as usize + 1) * dst_stride];
        for (i, &soff) in sx_table.iter().enumerate() {
            let doff = i * 4;
            drow[doff..doff + 4].copy_from_slice(&srow[soff..soff + 4]);
        }
    }
    dst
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
    chat_msgs: &[ChatMessage],
    chat_highlight: Option<&ChatHighlight>,
    twitch_alert: Option<&TwitchAlert>,
    mut health: Option<&mut Vec<(u64, FrameHealth)>>,
    mut native_sizes: Option<&mut HashMap<u64, (f32, f32)>>,
) -> Vec<u8> {
    let mut canvas = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
    for px in canvas.chunks_exact_mut(4) {
        px[3] = 255;
    }

    let scale_x = out_w as f32 / canvas_w;
    let scale_y = out_h as f32 / canvas_h;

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
                    blit_bgra(&mut canvas, out_w, out_h, &card, rect, [0.0, 0.0, 1.0, 1.0], opacity);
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
                    blit_bgra(&mut canvas, out_w, out_h, &card, rect, [0.0, 0.0, 1.0, 1.0], opacity);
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
                    blit_bgra(&mut canvas, out_w, out_h, &card, rect, [0.0, 0.0, 1.0, 1.0], opacity);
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
        blit_bgra(&mut canvas, out_w, out_h, &frame, dst_rect, uv, opacity);
    }

    canvas
}

/// Copia y mezcla (alpha blend) una región recortada de `src` sobre `dst` en BGRA.
fn blit_bgra(
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    src: &SourceFrame,
    rect: (f32, f32, f32, f32),
    uv: [f32; 4],
    opacity: f32,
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
    let max_sx = src.width - 1;
    let max_sy = src.height - 1;
    let op_u32 = (opacity * 255.0).round() as u32;
    let opaque_layer = op_u32 >= 255;

    let span_w = (x1 - x0) as usize;
    let mut sx_table = Vec::with_capacity(span_w);
    for dx in x0..x1 {
        let sx = (src_u_start + ((dx as f32 + 0.5) - rx) * du) as i32;
        sx_table.push((sx.clamp(0, max_sx as i32) as usize) * 4);
    }

    let src_stride = (src.width as usize) * 4;
    let dst_stride = (dst_w as usize) * 4;

    // Ruta rápida 1:1 opaca (sin escalado horizontal ni recorte parcial): copia directa por fila.
    let unit_scale = (du - 1.0).abs() < 1e-4 && (dv - 1.0).abs() < 1e-4 && opaque_layer;
    let start_sx_off = sx_table[0];
    let fast_row_copy = unit_scale
        && start_sx_off + span_w * 4 <= src_stride
        && src.bgra.get(3).copied() == Some(255)
        && src.bgra.last().copied() == Some(255);

    for dy in y0..y1 {
        let sy = (src_v_start + ((dy as f32 + 0.5) - ry) * dv) as i32;
        let src_row_off = (sy.clamp(0, max_sy as i32) as usize) * src_stride;
        let dst_row_off = (dy as usize) * dst_stride + (x0 as usize) * 4;
        let src_row = &src.bgra[src_row_off..src_row_off + src_stride];
        let dst_row = &mut dst[dst_row_off..dst_row_off + span_w * 4];

        if fast_row_copy {
            dst_row.copy_from_slice(&src_row[start_sx_off..start_sx_off + span_w * 4]);
            continue;
        }

        for (i, &sx_off) in sx_table.iter().enumerate() {
            let d = i * 4;
            let sa = src_row[sx_off + 3] as u32;
            if sa == 0 {
                continue;
            }
            let a = if opaque_layer { sa } else { (sa * op_u32) / 255 };
            if a >= 255 {
                dst_row[d] = src_row[sx_off];
                dst_row[d + 1] = src_row[sx_off + 1];
                dst_row[d + 2] = src_row[sx_off + 2];
                dst_row[d + 3] = 255;
            } else if a > 0 {
                let inv = 255 - a;
                dst_row[d] = ((src_row[sx_off] as u32 * a + dst_row[d] as u32 * inv) / 255) as u8;
                dst_row[d + 1] = ((src_row[sx_off + 1] as u32 * a + dst_row[d + 1] as u32 * inv) / 255) as u8;
                dst_row[d + 2] = ((src_row[sx_off + 2] as u32 * a + dst_row[d + 2] as u32 * inv) / 255) as u8;
                dst_row[d + 3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blit_composes_opaque_and_semi_transparent_layers() {
        let mut canvas = vec![0u8; 4 * 4 * 4];
        for px in canvas.chunks_exact_mut(4) {
            px[3] = 255;
        }
        let red = SourceFrame { width: 1, height: 1, bgra: vec![0, 0, 255, 255] };
        blit_bgra(&mut canvas, 4, 4, &red, (0.0, 0.0, 4.0, 4.0), [0.0, 0.0, 1.0, 1.0], 1.0);
        assert_eq!(&canvas[0..4], &[0, 0, 255, 255]);

        let blue_half = SourceFrame { width: 1, height: 1, bgra: vec![255, 0, 0, 255] };
        blit_bgra(&mut canvas, 4, 4, &blue_half, (0.0, 0.0, 2.0, 2.0), [0.0, 0.0, 1.0, 1.0], 0.5);
        assert!(canvas[0] > 100 && canvas[2] > 100);
        assert_eq!(&canvas[8..12], &[0, 0, 255, 255]);
    }

    #[test]
    fn fade_blends_between_previous_and_next_scene() {
        let mut next = vec![200u8; 8];
        let prev = vec![0u8; 8];
        apply_transition(&mut next, &prev, TransitionKind::Fade, 0.5);
        assert!(next.iter().all(|&b| (98..=102).contains(&b)));

        let mut mid = vec![200, 200, 200, 255];
        let prev_px = vec![100, 100, 100, 255];
        apply_transition(&mut mid, &prev_px, TransitionKind::FadeToBlack, 0.5);
        assert_eq!(&mid[0..3], &[0, 0, 0]);
        assert_eq!(mid[3], 255);
    }
}

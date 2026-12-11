//! Replay Buffer sin re-codificación (anillo de paquetes H.264/AAC en RAM).
//! Permite guardar los últimos N segundos en un archivo MP4 en <100 ms.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, ensure};
use gst::prelude::*;
use gstreamer as gst;
use parking_lot::Mutex;

/// Duración por defecto del búfer de repetición (30 segundos).
pub const DEFAULT_REPLAY_SECS: u64 = 30;
/// Techo duro de memoria del anillo (64 MiB) para evitar crecimiento descontrolado
/// si llegan paquetes sin keyframes frecuentes.
const MAX_REPLAY_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone)]
struct Packet {
    pts_ns: u64,
    is_keyframe: bool,
    data: Vec<u8>,
}

struct RingState {
    max_ns: u64,
    total_bytes: usize,
    video_caps: Option<gst::Caps>,
    video: VecDeque<Packet>,
}

#[derive(Clone)]
pub struct ReplayBuffer {
    inner: Arc<Mutex<RingState>>,
}

impl ReplayBuffer {
    pub fn new(seconds: u64) -> Self {
        Self {
            inner: Arc::new(Mutex::new(RingState {
                max_ns: seconds.max(5) * 1_000_000_000,
                total_bytes: 0,
                video_caps: None,
                video: VecDeque::new(),
            })),
        }
    }

    /// Registra un paquete H.264 codificado en el anillo y recorta lo anterior a `max_ns`
    /// respetando siempre el inicio en un keyframe y un techo duro de memoria.
    pub fn push_video(&self, caps: Option<gst::Caps>, buffer: &gst::BufferRef) {
        let Ok(map) = buffer.map_readable() else { return };
        let pts_ns = buffer.pts().map_or(0, |t| t.nseconds());
        let is_keyframe = !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
        let data = map.as_slice().to_vec();
        let pkt_bytes = data.len();

        let mut state = self.inner.lock();
        if state.video_caps.is_none() && caps.is_some() {
            state.video_caps = caps;
        }
        state.total_bytes = state.total_bytes.saturating_add(pkt_bytes);
        state.video.push_back(Packet { pts_ns, is_keyframe, data });

        let cutoff = pts_ns.saturating_sub(state.max_ns);
        // Busca el último keyframe con `pts_ns <= cutoff` para podar en bloque
        // todos los GOP antiguos sin quedarse bloqueado en delta frames intermedios.
        let mut prune_to = None;
        for (idx, pkt) in state.video.iter().enumerate().skip(1) {
            if pkt.pts_ns > cutoff {
                break;
            }
            if pkt.is_keyframe {
                prune_to = Some(idx);
            }
        }
        if let Some(idx) = prune_to {
            let freed: usize = state.video.drain(..idx).map(|p| p.data.len()).sum();
            state.total_bytes = state.total_bytes.saturating_sub(freed);
        }

        // Techo duro de RAM: si excede MAX_REPLAY_BYTES, avanza al siguiente keyframe
        // o descarta desde el frente si no hubiera otro keyframe aún.
        while state.total_bytes > MAX_REPLAY_BYTES && state.video.len() > 1 {
            if let Some(next_kf) = state.video.iter().enumerate().skip(1).find(|(_, p)| p.is_keyframe).map(|(i, _)| i) {
                let freed: usize = state.video.drain(..next_kf).map(|p| p.data.len()).sum();
                state.total_bytes = state.total_bytes.saturating_sub(freed);
            } else if let Some(removed) = state.video.pop_front() {
                state.total_bytes = state.total_bytes.saturating_sub(removed.data.len());
            } else {
                break;
            }
        }
    }

    /// Vuelca los paquetes almacenados (desde el primer keyframe válido) a un MP4 sin re-codificar.
    pub fn save_mp4(&self, destination: &Path) -> Result<()> {
        let (caps, packets) = {
            let state = self.inner.lock();
            let caps = state.video_caps.clone().context("no hay vídeo en el replay buffer")?;
            let start_idx = state
                .video
                .iter()
                .position(|p| p.is_keyframe)
                .context("no hay ningún keyframe en el replay buffer")?;
            let packets: Vec<Packet> = state.video.iter().skip(start_idx).cloned().collect();
            (caps, packets)
        };
        ensure!(!packets.is_empty(), "el replay buffer está vacío");

        let path_str = destination.to_str().context("ruta MP4 no es UTF-8")?;
        let pipeline = gst::parse::launch(
            "appsrc name=src format=time ! h264parse config-interval=-1 ! mp4mux start-time-selection=first faststart=true ! filesink name=sink",
        )?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow!("GStreamer no devolvió un pipeline"))?;
        pipeline.by_name("sink").context("falta filesink")?.set_property("location", path_str);
        let appsrc = pipeline
            .by_name("src")
            .context("falta appsrc")?
            .downcast::<gstreamer_app::AppSrc>()
            .map_err(|_| anyhow!("src no es AppSrc"))?;
        appsrc.set_caps(Some(&caps));

        let bus = pipeline.bus().context("falta bus de GStreamer")?;
        pipeline.set_state(gst::State::Playing)?;
        let base_pts = packets[0].pts_ns;
        for pkt in packets {
            let mut buf = gst::Buffer::from_slice(pkt.data);
            if let Some(m) = buf.get_mut() {
                let rel = gst::ClockTime::from_nseconds(pkt.pts_ns.saturating_sub(base_pts));
                m.set_pts(rel);
                m.set_dts(rel);
                if !pkt.is_keyframe {
                    m.set_flags(gst::BufferFlags::DELTA_UNIT);
                }
            }
            appsrc.push_buffer(buf).map_err(|_| anyhow!("error enviando paquete al replay MP4"))?;
        }
        let _ = appsrc.end_of_stream();
        let msg = bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(10),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        let _ = pipeline.set_state(gst::State::Null);
        match msg.as_ref().map(|m| m.view()) {
            Some(gst::MessageView::Eos(..)) => Ok(()),
            Some(gst::MessageView::Error(err)) => Err(anyhow!("error guardando replay MP4: {}", err.error())),
            _ => Err(anyhow!("tiempo agotado al cerrar replay MP4")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_buffer_prunes_old_keyframes_and_keeps_recent_window() {
        gst::init().unwrap();
        let ring = ReplayBuffer::new(5);
        for sec in 0..10u64 {
            let mut buf = gst::Buffer::from_slice(vec![0u8; 16]);
            buf.get_mut().unwrap().set_pts(gst::ClockTime::from_seconds(sec));
            ring.push_video(None, &buf);
        }
        let state = ring.inner.lock();
        assert!(state.video.len() <= 6, "debe podar paquetes antiguos: {}", state.video.len());
        assert!(state.video.front().unwrap().is_keyframe);
    }

    #[test]
    fn replay_buffer_prunes_old_gops_even_with_delta_frames() {
        gst::init().unwrap();
        let ring = ReplayBuffer::new(5);
        // 10 segundos a 10 fps con keyframe cada 20 frames (2 s), igual que un stream H.264 real.
        for i in 0..100u64 {
            let mut buf = gst::Buffer::from_slice(vec![0u8; 64]);
            let m = buf.get_mut().unwrap();
            m.set_pts(gst::ClockTime::from_mseconds(i * 100));
            if i % 20 != 0 {
                m.set_flags(gst::BufferFlags::DELTA_UNIT);
            }
            ring.push_video(None, &buf);
        }
        let state = ring.inner.lock();
        // La ventana de 5 s con GOP de 2 s debe conservar <= 70 paquetes (no los 100).
        assert!(state.video.len() <= 70, "debe podar GOPs antiguos con delta frames: {}", state.video.len());
        assert!(state.video.front().unwrap().is_keyframe);
        assert_eq!(state.total_bytes, state.video.len() * 64);
    }
}

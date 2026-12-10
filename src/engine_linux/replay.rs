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

#[derive(Clone)]
struct Packet {
    pts_ns: u64,
    is_keyframe: bool,
    data: Vec<u8>,
}

struct RingState {
    max_ns: u64,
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
                video_caps: None,
                video: VecDeque::new(),
            })),
        }
    }

    /// Registra un paquete H.264 codificado en el anillo y recorta lo anterior a `max_ns`.
    pub fn push_video(&self, caps: Option<gst::Caps>, buffer: &gst::BufferRef) {
        let Ok(map) = buffer.map_readable() else { return };
        let pts_ns = buffer.pts().map_or(0, |t| t.nseconds());
        let is_keyframe = !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
        let mut state = self.inner.lock();
        if state.video_caps.is_none() && caps.is_some() {
            state.video_caps = caps;
        }
        state.video.push_back(Packet { pts_ns, is_keyframe, data: map.as_slice().to_vec() });
        let cutoff = pts_ns.saturating_sub(state.max_ns);
        // Mantener siempre al menos un keyframe al inicio de la ventana.
        while state.video.len() > 2 {
            let can_drop = state.video.get(1).is_some_and(|next| next.pts_ns <= cutoff && next.is_keyframe);
            if can_drop {
                state.video.pop_front();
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
            "appsrc name=src format=time ! h264parse ! mp4mux ! filesink name=sink",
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
}

//! Selección automática del codificador H.264 por hardware en Linux:
//! 1. NVIDIA NVENC (`nvh264enc`)
//! 2. Intel / AMD VA-API (`vah264enc`)
//! 3. Vulkan Video (`vulkanh264enc`)
//! 4. Software universal (`x264enc`)

use std::collections::HashMap;
use std::sync::Mutex;

use gstreamer as gst;
use gst::prelude::*;

use crate::config::{Config, EncoderKind};

static PROBE_CACHE: Mutex<Option<HashMap<String, bool>>> = Mutex::new(None);

pub struct SelectedEncoder {
    /// Elemento de conversión de color (p. ej. `vapostproc` en GPU o `videoconvert n-threads=0`).
    pub converter: String,
    pub caps: String,
    pub element: String,
}

/// Elige el mejor codificador H.264 disponible y validado en esta máquina.
pub fn select_h264(config: &Config, width: u32, height: u32, bitrate: u32, name: &str) -> SelectedEncoder {
    let frame_rate = config.video.fps.clamp(15, 60);
    let keyframe = config.output.keyframe_interval_sec * frame_rate;
    let raw_caps = |format: &str| {
        format!("video/x-raw,format={format},width={width},height={height},framerate={frame_rate}/1,pixel-aspect-ratio=1/1")
    };
    let bgra_caps = raw_caps("BGRA");

    if config.output.encoder != EncoderKind::H264Software {
        let nv12 = raw_caps("NV12");
        let va_nv12 = format!(
            "video/x-raw(memory:VAMemory),format=NV12,width={width},height={height},framerate={frame_rate}/1,pixel-aspect-ratio=1/1"
        );
        let va_enc = format!(
            "vah264enc name={name} rate-control=cbr b-frames=0 bitrate={bitrate} key-int-max={keyframe}"
        );
        let candidates: [(&str, &str, String, String); 4] = [
            (
                "nvh264enc",
                "videoconvert n-threads=0",
                nv12.clone(),
                format!("nvh264enc name={name} rc-mode=cbr bitrate={bitrate} gop-size={keyframe} zerolatency=true"),
            ),
            // Conversión BGRA->NV12 en GPU (VA-API VAMemory): ~13x menos CPU que videoconvert.
            ("vah264enc", "vapostproc", va_nv12, va_enc.clone()),
            ("vah264enc", "videoconvert n-threads=0", nv12.clone(), va_enc),
            (
                "vulkanh264enc",
                "videoconvert n-threads=0",
                nv12,
                format!("vulkanh264enc name={name}"),
            ),
        ];
        for (factory, converter, caps, element) in candidates {
            if converter == "vapostproc" && gst::ElementFactory::find("vapostproc").is_none() {
                continue;
            }
            if probe_encoder(factory, &bgra_caps, converter, &caps, &element) {
                log::info!(
                    "Codificador hardware seleccionado ({name}): {converter}+{factory} {width}x{height}@{frame_rate}"
                );
                return SelectedEncoder { converter: converter.into(), caps, element };
            }
        }
    }

    SelectedEncoder {
        converter: "videoconvert n-threads=0".into(),
        caps: raw_caps("I420"),
        element: format!(
            "x264enc name={name} speed-preset=veryfast tune=zerolatency bitrate={bitrate} key-int-max={keyframe}"
        ),
    }
}

/// Etiqueta legible para la barra de estado según el plugin GStreamer activo.
pub fn label_for_factory(factory: &str, vertical: bool) -> &'static str {
    match (factory, vertical) {
        ("nvh264enc" | "nvautogpuh264enc", false) => "NVENC H.264",
        ("nvh264enc" | "nvautogpuh264enc", true) => "NVENC H.264 (9:16)",
        ("vah264enc", false) => "VA-API H.264",
        ("vah264enc", true) => "VA-API H.264 (9:16)",
        ("vulkanh264enc", false) => "Vulkan H.264",
        ("vulkanh264enc", true) => "Vulkan H.264 (9:16)",
        (_, false) => "x264 H.264",
        (_, true) => "x264 H.264 (9:16)",
    }
}

fn probe_encoder(factory: &str, in_caps: &str, converter: &str, out_caps: &str, element: &str) -> bool {
    let cache_key = format!("{factory}|{converter}");
    if let Ok(guard) = PROBE_CACHE.lock()
        && let Some(map) = guard.as_ref()
        && let Some(&cached) = map.get(&cache_key)
    {
        return cached;
    }
    if gst::ElementFactory::find(factory).is_none() {
        return false;
    }
    let description =
        format!("videotestsrc num-buffers=3 ! {in_caps} ! {converter} ! {out_caps} ! {element} ! h264parse ! fakesink");
    let Some(pipeline) = gst::parse::launch(&description)
        .ok()
        .and_then(|el| el.downcast::<gst::Pipeline>().ok())
    else {
        return false;
    };
    let Some(bus) = pipeline.bus() else { return false };
    let ok = pipeline.set_state(gst::State::Playing).is_ok()
        && bus
            .timed_pop_filtered(
                gst::ClockTime::from_seconds(2),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            )
            .is_some_and(|msg| msg.type_() == gst::MessageType::Eos);
    let result = pipeline.set_state(gst::State::Null).is_ok() && ok;
    if let Ok(mut guard) = PROBE_CACHE.lock() {
        guard.get_or_insert_with(HashMap::new).insert(cache_key, result);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_preference_always_selects_x264() {
        gst::init().unwrap();
        let mut config = Config::default();
        config.output.encoder = EncoderKind::H264Software;
        let selected = select_h264(&config, 1280, 720, 4500, "encoder");
        assert!(selected.element.starts_with("x264enc "));
        assert!(selected.caps.contains("format=I420"));
        assert!(selected.converter.starts_with("videoconvert"));
    }

    #[test]
    fn vaapi_prefers_vapostproc_gpu_when_available() {
        gst::init().unwrap();
        if gst::ElementFactory::find("vapostproc").is_none()
            || gst::ElementFactory::find("vah264enc").is_none()
        {
            return;
        }
        let mut config = Config::default();
        config.output.encoder = EncoderKind::H264Hardware;
        let selected = select_h264(&config, 1280, 720, 4500, "encoder");
        if selected.element.starts_with("vah264enc ") {
            assert_eq!(selected.converter, "vapostproc");
            assert!(selected.caps.contains("memory:VAMemory"));
        }
    }

    #[test]
    fn encoder_labels_cover_all_gpu_vendors() {
        assert_eq!(label_for_factory("nvh264enc", false), "NVENC H.264");
        assert_eq!(label_for_factory("vah264enc", true), "VA-API H.264 (9:16)");
        assert_eq!(label_for_factory("vulkanh264enc", false), "Vulkan H.264");
        assert_eq!(label_for_factory("x264enc", false), "x264 H.264");
    }
}

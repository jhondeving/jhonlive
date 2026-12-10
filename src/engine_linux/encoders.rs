//! Selección automática del codificador H.264 por hardware en Linux:
//! 1. NVIDIA NVENC (`nvh264enc`)
//! 2. Intel / AMD VA-API (`vah264enc`)
//! 3. Vulkan Video (`vulkanh264enc`)
//! 4. Software universal (`x264enc`)

use gstreamer as gst;
use gst::prelude::*;

use crate::config::{Config, EncoderKind};

pub struct SelectedEncoder {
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

    if config.output.encoder != EncoderKind::H264Software {
        let nv12 = raw_caps("NV12");
        let candidates = [
            (
                "nvh264enc",
                format!("nvh264enc name={name} rc-mode=cbr bitrate={bitrate} gop-size={keyframe} zerolatency=true"),
            ),
            (
                "vah264enc",
                format!("vah264enc name={name} rate-control=cbr b-frames=0 bitrate={bitrate} key-int-max={keyframe}"),
            ),
            (
                "vulkanh264enc",
                format!("vulkanh264enc name={name}"),
            ),
        ];
        for (factory, element) in candidates {
            if probe_encoder(factory, &nv12, &element) {
                log::info!("Codificador hardware seleccionado ({name}): {factory} {width}x{height}@{frame_rate}");
                return SelectedEncoder { caps: nv12, element };
            }
        }
    }

    SelectedEncoder {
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

fn probe_encoder(factory: &str, caps: &str, element: &str) -> bool {
    if gst::ElementFactory::find(factory).is_none() {
        return false;
    }
    let description = format!("videotestsrc num-buffers=3 ! {caps} ! {element} ! h264parse ! fakesink");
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
    pipeline.set_state(gst::State::Null).is_ok() && ok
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
    }

    #[test]
    fn encoder_labels_cover_all_gpu_vendors() {
        assert_eq!(label_for_factory("nvh264enc", false), "NVENC H.264");
        assert_eq!(label_for_factory("vah264enc", true), "VA-API H.264 (9:16)");
        assert_eq!(label_for_factory("vulkanh264enc", false), "Vulkan H.264");
        assert_eq!(label_for_factory("x264enc", false), "x264 H.264");
    }
}

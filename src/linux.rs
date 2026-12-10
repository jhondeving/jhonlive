//! Captura Wayland mediante el portal del escritorio y PipeWire.

use std::future::Future;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::{AtomicBool, AtomicU64, Ordering}};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use ashpd::desktop::{
    PersistMode, Session,
    screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType},
};
use futures_util::StreamExt;
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_allocators::{DmaBufAllocator, DmaBufMemory};
use gstreamer_video::{VideoFormat, VideoMeta};
use tokio::{signal::unix::{SignalKind, signal}, sync::oneshot};

use crate::config::{Config, EncoderKind};
use crate::rtmp_url::{RtmpUrl, parse_url};

const USAGE: &str = "\
Uso de Midulive en Linux:
  midulive [--gui]                         (ventana principal)
  midulive --simple-ui                     (ventana alternativa)
  midulive --record <archivo.mp4> [--no-mic]
  midulive --stream <url-rtmp-o-rtmps> [--no-mic]  (clave en MIDULIVE_STREAM_KEY)
  midulive --import-obs --dry-run [--obs-dir <carpeta>]

Selecciona la pantalla o ventana en el diálogo del escritorio.
--no-mic desactiva el micrófono; el audio del sistema se configura desde la ventana.
Pulsa Ctrl+C para terminar y cerrar la grabación o emisión.";

pub fn cli(args: &[String]) -> i32 {
    let (operation, no_mic) = match args.get(1..).unwrap_or_default() {
        [flag, ..] if flag == "--import-obs" => return crate::obs_import::cli(args),
        [] => return launch_window(),
        [flag] if flag == "--gui" => return launch_window(),
        [flag] if flag == "--simple-ui" => return launch_simple_window(),
        [flag] if flag == "--help" || flag == "-h" => {
            println!("{USAGE}");
            return 0;
        }
        [flag, target, rest @ ..]
            if matches!(rest, [] | [_]) && rest.first().is_none_or(|arg| arg == "--no-mic") =>
        {
            let output = match flag.as_str() {
                "--record" => record_output(Path::new(target)),
                "--stream" => stream_output(target),
                _ => {
                    eprintln!("{USAGE}");
                    return 2;
                }
            };
            (output, !rest.is_empty())
        }
        _ => {
            eprintln!("{USAGE}");
            return 2;
        }
    };
    if let Err(error) = operation.and_then(|output| run(output, no_mic)) {
        eprintln!("Midulive: {error:#}");
        return 1;
    }
    0
}

fn launch_window() -> i32 {
    crate::logging::init();
    crate::ui::run();
    0
}

fn launch_simple_window() -> i32 {
    match crate::linux_ui::run() {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("Midulive: no se pudo abrir la ventana: {error}");
            1
        }
    }
}

pub(super) enum Output {
    Preview,
    #[allow(dead_code)]
    Interactive,
    Recording { destination: PathBuf, temp: tempfile::NamedTempFile },
    Stream { server: RtmpUrl, key: String },
    StreamAndRecording {
        destination: PathBuf,
        temp: tempfile::NamedTempFile,
        server: RtmpUrl,
        key: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CaptureSource {
    Any,
    Window,
    Monitor,
}

enum VideoInput {
    Screen,
    #[cfg(test)]
    Synthetic(&'static str),
}

pub(crate) fn recording_parts(path: &Path) -> Result<(PathBuf, tempfile::NamedTempFile)> {
    ensure!(
        path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("mp4")),
        "la grabación necesita un destino con extensión .mp4"
    );
    match path.symlink_metadata() {
        Ok(_) => bail!("el archivo {} ya existe", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error).with_context(|| format!("no se pudo comprobar {}", path.display())),
    }
    let dir = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let temp = tempfile::Builder::new()
        .prefix(".midulive-")
        .suffix(".mp4")
        .tempfile_in(dir)
        .with_context(|| format!("no se puede crear una grabación en {}", dir.display()))?;
    Ok((path.to_owned(), temp))
}

pub(super) fn record_output(path: &Path) -> Result<Output> {
    let (destination, temp) = recording_parts(path)?;
    Ok(Output::Recording { destination, temp })
}

fn stream_output(server: &str) -> Result<Output> {
    let key = std::env::var("MIDULIVE_STREAM_KEY").unwrap_or_default();
    stream_destination(server, &key).context("para emitir desde la terminal, pasa la clave en MIDULIVE_STREAM_KEY")
}

pub(crate) fn stream_parts(server: &str, key: &str) -> Result<(RtmpUrl, String)> {
    let parsed = parse_url(server)?;
    ensure!(!parsed.app.is_empty() && parsed.port != 0, "indica el servidor RTMP y su aplicación, por ejemplo rtmp://localhost/live");
    ensure!(
        !server.trim().contains(['@', '?', '#']) && !server.trim().chars().any(char::is_whitespace),
        "la URL debe contener sólo el servidor y la aplicación"
    );
    let key = key.trim();
    ensure!(!key.is_empty(), "falta la clave de emisión");
    Ok((parsed, key.to_owned()))
}

pub(super) fn stream_destination(server: &str, key: &str) -> Result<Output> {
    let (server, key) = stream_parts(server, key)?;
    Ok(Output::Stream { server, key })
}

pub(super) fn stream_and_record_output(server: &str, key: &str, path: &Path) -> Result<Output> {
    let (server, key) = stream_parts(server, key)?;
    let (destination, temp) = recording_parts(path)?;
    Ok(Output::StreamAndRecording { server, key, destination, temp })
}

fn run(output: Output, no_mic: bool) -> Result<()> {
    let mut config = Config::load();
    if no_mic {
        config.audio.mic_enabled = false;
    }
    run_session(&config, output, CaptureSource::Any, None, None)?;
    Ok(())
}

// La ventana de control muestra la vista previa a ~1100 px de ancho. Si se
// captura a 640×360 y egui la amplía, el texto pequeño se vuelve ilegible.
pub(super) const PREVIEW_SIZE: [usize; 2] = [1280, 720];
const PREVIEW_FPS: u32 = 15;
const INTERACTIVE_PREVIEW_FPS: u32 = 30;
pub(super) type PreviewCallback = Box<dyn Fn(Vec<u8>) + Send + Sync>;

struct RecordingSink {
    mux: &'static str,
    eos: Arc<AtomicBool>,
}

pub(super) fn run_session(
    config: &Config,
    output: Output,
    source: CaptureSource,
    preview: Option<PreviewCallback>,
    stop: Option<oneshot::Receiver<()>>,
) -> Result<Option<PathBuf>> {
    gst::init().context("no se pudo inicializar GStreamer")?;
    let mut audio = Vec::new();
    if !matches!(output, Output::Preview) {
        if config.audio.mic_enabled && !config.audio.mic_muted {
            audio.push(("pulsesrc", config.audio.mic_volume));
        }
        if config.audio.system_enabled && !config.audio.system_muted {
            audio.push(("pulsesrc device=@DEFAULT_MONITOR@", config.audio.system_volume));
        }
    }
    let pipeline = build_pipeline(config, &output, VideoInput::Screen, &audio, preview.is_some())?;
    if let Some(preview) = preview {
        configure_preview(&pipeline, preview)?;
    }
    let recording = match &output {
        Output::Recording { .. } => Some(RecordingSink {
            mux: "mux",
            eos: track_filesink_eos(&pipeline, "output")?,
        }),
        Output::StreamAndRecording { .. } => Some(RecordingSink {
            mux: "file_mux",
            eos: track_filesink_eos(&pipeline, "file_output")?,
        }),
        _ => None,
    };
    let recording_video = recording.as_ref()
        .map(|recording| track_recorded_video(&pipeline, recording.mux))
        .transpose()?;
    let streaming = matches!(output, Output::Stream { .. } | Output::StreamAndRecording { .. });
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let Some(end) = runtime.block_on(capture(&pipeline, streaming, recording.as_ref(), source, stop))? else {
        return Ok(None);
    };
    match output {
        Output::Recording { destination, temp } => {
            finish_recording(destination, temp, recording_video, end, false)
        }
        Output::StreamAndRecording { destination, temp, .. } => {
            finish_recording(destination, temp, recording_video, end, true)
        }
        _ => match end {
            CaptureEnd::Finished => Ok(None),
            CaptureEnd::Interrupted(error) => Err(error),
        },
    }
}

fn finish_recording(
    destination: PathBuf,
    temp: tempfile::NamedTempFile,
    recording_video: Option<Arc<AtomicBool>>,
    end: CaptureEnd,
    streaming: bool,
) -> Result<Option<PathBuf>> {
    let has_video = recording_video.is_some_and(|seen| seen.load(Ordering::Relaxed));
    if !has_video {
        return match end {
            CaptureEnd::Finished => Err(anyhow!("la captura terminó antes de recibir vídeo; no se guardó el MP4")),
            CaptureEnd::Interrupted(error) => Err(error.context("la captura se interrumpió antes de recibir vídeo")),
        };
    }
    save_recording(&destination, temp)?;
    match end {
        CaptureEnd::Finished => Ok(Some(destination)),
        CaptureEnd::Interrupted(error) => {
            let context = if streaming {
                format!("emisión interrumpida; se guardó el vídeo disponible en {}", destination.display())
            } else {
                format!("captura interrumpida; se guardó el vídeo disponible en {}", destination.display())
            };
            Err(error.context(context))
        }
    }
}

fn track_recorded_video(pipeline: &gst::Pipeline, mux: &str) -> Result<Arc<AtomicBool>> {
    let pad = pipeline.by_name(mux).and_then(|mux| mux.static_pad("video_0"))
        .with_context(|| format!("falta la pista de vídeo del MP4 en {mux}"))?;
    let seen = Arc::new(AtomicBool::new(false));
    let first_video = seen.clone();
    pad.add_probe(gst::PadProbeType::BUFFER | gst::PadProbeType::BUFFER_LIST, move |_, _| {
        first_video.store(true, Ordering::Relaxed);
        gst::PadProbeReturn::Remove
    }).context("no se pudo comprobar la entrada de vídeo del MP4")?;
    Ok(seen)
}

fn track_filesink_eos(pipeline: &gst::Pipeline, sink: &str) -> Result<Arc<AtomicBool>> {
    let pad = pipeline.by_name(sink)
        .with_context(|| format!("falta la salida {sink}"))?
        .static_pad("sink")
        .with_context(|| format!("la salida {sink} no tiene entrada"))?;
    let eos = Arc::new(AtomicBool::new(false));
    let seen = eos.clone();
    pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_pad, info| {
        if info.event().is_some_and(|event| event.type_() == gst::EventType::Eos) {
            seen.store(true, Ordering::Relaxed);
        }
        gst::PadProbeReturn::Ok
    }).context("no se pudo vigilar el cierre de la grabación")?;
    Ok(eos)
}

async fn wait_for_filesink_eos(eos: &AtomicBool) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !eos.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.context("se agotó el tiempo al cerrar la grabación")?;
    Ok(())
}

/// Cierra el mux del MP4 sin depender de la rama RTMP. Si el servidor remoto
/// se cayó, sus colas pueden quedar bloqueadas y el EOS de las fuentes nunca
/// llegaría al mux del archivo; enviarlo directo a sus pads sí lo finaliza.
async fn finalize_recording(pipeline: &gst::Pipeline, mux: &str, eos: &AtomicBool) -> Result<()> {
    let pads = pipeline.by_name(mux)
        .with_context(|| format!("falta el mux {mux}"))?
        .sink_pads()
        .into_iter()
        .filter(|pad| pad.is_linked())
        .collect::<Vec<_>>();
    ensure!(!pads.is_empty(), "el mux {mux} no tiene entradas conectadas");
    std::thread::spawn(move || {
        for pad in pads {
            pad.send_event(gst::event::Eos::new());
        }
    });
    wait_for_filesink_eos(eos).await
}

pub(crate) fn save_recording(destination: &Path, temp: tempfile::NamedTempFile) -> Result<()> {
    if let Err(error) = temp.persist_noclobber(destination) {
        let move_error = error.error;
        let (_, recovery_path) = error.file.keep().with_context(|| {
            format!("no se pudo guardar {} ({move_error}) ni conservar la copia temporal", destination.display())
        })?;
        return Err(move_error)
            .with_context(|| format!("no se pudo guardar {}; grabación conservada en {}", destination.display(), recovery_path.display()));
    }
    println!("Grabación guardada en {}", destination.display());
    Ok(())
}

pub(crate) fn hardware_encoder_works(caps: &str, encoder: &str) -> bool {
    if gst::ElementFactory::find("vah264enc").is_none() {
        return false;
    }
    // La presencia del plugin no garantiza que el driver acepte esta resolución
    // y este bitrate. Compruébalo antes de pedir una sesión al portal.
    let description = format!("videotestsrc num-buffers=3 ! {caps} ! {encoder} ! h264parse ! fakesink");
    let Some(pipeline) = gst::parse::launch(&description).ok()
        .and_then(|element| element.downcast::<gst::Pipeline>().ok())
    else {
        return false;
    };
    let Some(bus) = pipeline.bus() else { return false };
    let worked = pipeline.set_state(gst::State::Playing).is_ok()
        && bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(2),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        ).is_some_and(|message| message.type_() == gst::MessageType::Eos);
    pipeline.set_state(gst::State::Null).is_ok() && worked
}

fn prepare_screen_buffer(
    allocator: &DmaBufAllocator,
    buffer: &gst::Buffer,
    caps: &gst::CapsRef,
) -> Result<Option<gst::Buffer>> {
    let caps = caps.structure(0).context("faltan los parámetros del fotograma DMA-BUF")?;
    let meta = buffer.meta::<VideoMeta>().context("PipeWire no indicó la disposición del fotograma")?;
    let width = caps.get::<i32>("width")?;
    let height = caps.get::<i32>("height")?;
    ensure!(width > 0 && height > 0 && meta.width() == width as u32 && meta.height() == height as u32,
        "las dimensiones DMA-BUF no coinciden con el formato negociado");
    ensure!(matches!(meta.format(), VideoFormat::Bgra | VideoFormat::Bgrx)
        && meta.offset() == [0] && buffer.n_memory() == 1,
        "se esperaba un fotograma DMA-BUF BGRA o BGRx de un solo plano");
    let stride = usize::try_from(meta.stride()[0])?;
    let row_bytes = (width as usize).checked_mul(4).context("el ancho del fotograma desborda")?;
    ensure!(stride >= row_bytes, "el stride DMA-BUF es demasiado pequeño");
    let plane_bytes = stride.checked_mul(height as usize).context("el tamaño del fotograma desborda")?;
    let memory = buffer.peek_memory(0).downcast_memory_ref::<DmaBufMemory>()
        .context("PipeWire no entregó un descriptor DMA-BUF")?;
    let Some(memory) = platform::dmabuf::sized_plane(allocator, memory, plane_bytes)? else {
        return Ok(None);
    };
    let mut replacement = gst::Buffer::new();
    let writable = replacement.make_mut();
    writable.append_memory(memory);
    buffer.copy_into(writable, gst::BufferCopyFlags::FLAGS | gst::BufferCopyFlags::TIMESTAMPS, ..)?;
    VideoMeta::add_full(writable, meta.video_frame_flags(), meta.format(), meta.width(),
        meta.height(), meta.offset(), meta.stride())?;
    // Conserva el fotograma original hasta que EGL termine de leerlo. De lo
    // contrario PipeWire puede reutilizar su búfer mientras sigue en pantalla.
    gst::ParentBufferMeta::add(writable, buffer);
    Ok(Some(replacement))
}

/// Algunos compositores (niri incluido) entregan todos los fotogramas del
/// portal con el mismo PTS. `videorate drop-only` los interpreta como
/// duplicados y descarta todos salvo el primero, así que la grabación acaba
/// con un solo frame. Se les asigna el instante real de llegada para que el
/// ritmo lo marque la captura y no un timestamp inválido.
fn timestamp_screen_frames(pipeline: &gst::Pipeline) -> Result<()> {
    let pad = pipeline.by_name("screen").and_then(|screen| screen.static_pad("src"))
        .context("falta la salida de la captura de pantalla")?;
    let pipeline = pipeline.downgrade();
    let first = Arc::new(AtomicU64::new(u64::MAX));
    pad.add_probe(gst::PadProbeType::BUFFER, move |_pad, info| {
        let Some(gst::PadProbeData::Buffer(buffer)) = info.data.as_mut() else {
            return gst::PadProbeReturn::Ok;
        };
        let Some(clock) = pipeline.upgrade().and_then(|pipeline| pipeline.clock()) else {
            return gst::PadProbeReturn::Ok;
        };
        let now = clock.time().nseconds();
        let start = match first.compare_exchange(
            u64::MAX, now, Ordering::Relaxed, Ordering::Relaxed,
        ) {
            Ok(_) => now,
            Err(start) => start,
        };
        let pts = gst::ClockTime::from_nseconds(now.saturating_sub(start));
        let buffer = buffer.make_mut();
        buffer.set_pts(pts);
        buffer.set_dts(pts);
        gst::PadProbeReturn::Ok
    }).context("no se pudo fechar la captura de pantalla")?;
    Ok(())
}

pub(crate) fn guard_screen_upload(pipeline: &gst::Pipeline) -> Result<()> {
    let pad = pipeline.by_name("screen_upload").and_then(|upload| upload.static_pad("sink"))
        .context("falta la entrada DMA-BUF")?;
    let allocator = DmaBufAllocator::new();
    pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
        let Some(gst::PadProbeData::Buffer(buffer)) = info.data.as_mut() else {
            return gst::PadProbeReturn::Drop;
        };
        let prepared = pad.current_caps().context("faltan las capacidades DMA-BUF")
            .and_then(|caps| prepare_screen_buffer(&allocator, buffer, &caps));
        match prepared {
            Ok(replacement) => {
                if let Some(replacement) = replacement {
                    *buffer = replacement;
                }
                gst::PadProbeReturn::Ok
            }
            Err(error) => {
                if let Some(upload) = pad.parent_element() {
                    gst::element_error!(upload, gst::StreamError::Format, ("Fotograma de PipeWire incompatible: {error:#}"));
                }
                gst::PadProbeReturn::Drop
            }
        }
    }).context("no se pudo proteger la entrada DMA-BUF")?;
    Ok(())
}

#[allow(dead_code)]
pub(crate) fn interactive_pipeline(config: &Config, preview: PreviewCallback) -> Result<gst::Pipeline> {
    gst::init().context("no se pudo inicializar GStreamer")?;
    let mut inputs = Vec::new();
    if config.audio.mic_enabled {
        inputs.push(("pulsesrc name=microphone", if config.audio.mic_muted { 0. } else { config.audio.mic_volume }));
    }
    if config.audio.system_enabled {
        inputs.push(("pulsesrc name=desktop_audio device=@DEFAULT_MONITOR@", if config.audio.system_muted { 0. } else { config.audio.system_volume }));
    }
    let pipeline = build_pipeline(config, &Output::Interactive, VideoInput::Screen, &inputs, true)?;
    if let Some((source, id)) = pipeline.by_name("microphone").zip(config.audio.mic_device.as_ref()) {
        source.set_property("device", id);
    }
    configure_preview(&pipeline, preview)?;
    Ok(pipeline)
}

fn build_pipeline(
    config: &Config,
    output: &Output,
    video: VideoInput,
    audio: &[(&str, f32)],
    with_preview: bool,
) -> Result<gst::Pipeline> {
    // Las cadenas de entrada son fragmentos internos. Rutas, servidor y clave
    // se pasan como propiedades, jamás como texto de la descripción del pipeline.
    let mut description = String::from(match output {
        Output::Preview | Output::Interactive => "",
        Output::Recording { .. } => "mp4mux name=mux ! filesink name=output",
        Output::Stream { server, .. } if server.tls => "flvmux name=mux streamable=true ! rtmp2sink name=output scheme=rtmps",
        Output::Stream { .. } => "flvmux name=mux streamable=true ! rtmp2sink name=output",
        Output::StreamAndRecording { server, .. } if server.tls => {
            "flvmux name=mux streamable=true ! rtmp2sink name=output scheme=rtmps \
             mp4mux name=file_mux ! filesink name=file_output"
        }
        Output::StreamAndRecording { .. } => {
            "flvmux name=mux streamable=true ! rtmp2sink name=output \
             mp4mux name=file_mux ! filesink name=file_output"
        }
    });
    let frame_rate = config.video.fps;
    let keyframe = config.output.keyframe_interval_sec * frame_rate;
    let bitrate = config.output.video_bitrate_kbps;
    let (width, height) = (config.video.width, config.video.height);
    let video_branch = match output {
        Output::Preview => "",
        Output::Interactive => " ! video/x-h264,stream-format=avc,alignment=au ! tee name=video_encoded allow-not-linked=true",
        Output::Recording { .. } => " ! queue ! mux.video_0",
        Output::Stream { .. } => " ! queue ! mux.video",
        Output::StreamAndRecording { .. } => {
            " ! tee name=video_encoded \
             video_encoded. ! queue ! mux.video \
             video_encoded. ! queue ! file_mux.video_0"
        }
    };
    let uses_pipewire = matches!(video, VideoInput::Screen);
    let interactive_bgra = uses_pipewire && matches!(output, Output::Interactive);
    let capture_fps = match output {
        Output::Preview => PREVIEW_FPS,
        Output::Interactive if with_preview => frame_rate.max(INTERACTIVE_PREVIEW_FPS),
        _ if with_preview => frame_rate.max(PREVIEW_FPS),
        _ => frame_rate,
    };
    let raw_format = if interactive_bgra { "BGRA" } else { "RGBA" };
    let (source, import, download) = match video {
        // glupload también puede recurrir a una copia de CPU bajo DMA_DRM.
        // Limita esa ruta a formatos lineales y valida cada plano antes de EGL.
        VideoInput::Screen => (
            "pipewiresrc name=screen keepalive-time=1000",
            format!(
                " ! video/x-raw(memory:DMABuf),format=DMA_DRM,drm-format=(string){{AR24,XR24}},pixel-aspect-ratio=1/1 \
                  ! glupload name=screen_upload ! glcolorconvert ! video/x-raw(memory:GLMemory),format={raw_format}"
            ),
            format!(" ! gldownload ! video/x-raw,format={raw_format}"),
        ),
        #[cfg(test)]
        VideoInput::Synthetic(source) => (source, String::new(), String::new()),
    };
    // El descarte se hace con los fotogramas aún en la GPU, antes de leer los píxeles.
    description.push_str(&format!(
        " {source} ! queue name=video_input leaky=downstream max-size-buffers=2{import} \
          ! videorate drop-only=true max-rate={capture_fps}{download} ! tee name=frames"
    ));
    if with_preview {
        let [preview_width, preview_height] = PREVIEW_SIZE;
        let preview_fps = if interactive_bgra { INTERACTIVE_PREVIEW_FPS } else { PREVIEW_FPS };
        let preview_rate = if capture_fps > preview_fps {
            format!(" ! videorate drop-only=true max-rate={preview_fps}")
        } else {
            String::new()
        };
        description.push_str(&format!(
            " frames. ! queue leaky=downstream max-size-buffers=2{preview_rate} \
             ! videoscale add-borders=true \
             ! video/x-raw,format={raw_format},width={preview_width},height={preview_height},pixel-aspect-ratio=1/1 \
             ! appsink name=preview max-buffers=1 drop=true sync=false wait-on-eos=false"
        ));
    }
    if !matches!(output, Output::Preview) {
        let raw_caps = |format| {
            format!("video/x-raw,format={format},width={width},height={height},framerate={frame_rate}/1,pixel-aspect-ratio=1/1")
        };
        let hardware_caps = raw_caps("NV12");
        let hardware_encoder = format!(
            "vah264enc name=encoder rate-control=cbr b-frames=0 bitrate={bitrate} key-int-max={keyframe}"
        );
        let (caps, encoder) = if config.output.encoder != EncoderKind::H264Software
            && hardware_encoder_works(&hardware_caps, &hardware_encoder)
        {
            (hardware_caps, hardware_encoder)
        } else {
            (raw_caps("I420"), format!(
                "x264enc name=encoder speed-preset=veryfast tune=zerolatency bitrate={bitrate} key-int-max={keyframe}"
            ))
        };
        let gate = if matches!(output, Output::Interactive) {
            " ! valve name=encoding_gate drop=true drop-mode=forward-sticky-events"
        } else { "" };
        description.push_str(&format!(
            " frames. ! queue{gate} ! videoconvert ! videoscale ! videorate \
              ! {caps} ! {encoder} ! h264parse{video_branch}"
        ));
    }
    // mp4mux reserva un pad por pista; flvmux tiene un único pad de audio.
    if !audio.is_empty() {
        let audio_branch = match output {
            Output::Preview => unreachable!("la vista previa no captura audio"),
            Output::Interactive => " ! audio/mpeg,mpegversion=4,stream-format=raw ! tee name=audio_encoded allow-not-linked=true",
            Output::Recording { .. } => " ! queue ! mux.audio_0",
            Output::Stream { .. } => " ! queue ! mux.audio",
            Output::StreamAndRecording { .. } => {
                " ! tee name=audio_encoded \
                 audio_encoded. ! queue ! mux.audio \
                 audio_encoded. ! queue ! file_mux.audio_0"
            }
        };
        let audio_bitrate = config.output.audio_bitrate_kbps * 1000;
        let audio_gate = if matches!(output, Output::Interactive) {
            " ! level name=master_level interval=50000000 ! valve name=audio_gate drop=true drop-mode=forward-sticky-events"
        } else { "" };
        description.push_str(&format!(
            " audiomixer name=audio_mix ignore-inactive-pads=true{audio_gate} \
             ! avenc_aac bitrate={audio_bitrate} ! aacparse{audio_branch}"
        ));
        for (index, (source, volume)) in audio.iter().enumerate() {
            let levels = if matches!(output, Output::Interactive) {
                format!(" ! level name=level_{index} interval=50000000")
            } else { String::new() };
            description.push_str(&format!(
                " {source} ! queue name=audio_input_{index} leaky=downstream ! audioconvert ! audioresample \
                 ! audio/x-raw,format=F32LE,rate=48000,channels=2 ! volume name=volume_{index} volume={volume}{levels} ! audio_mix."
            ));
        }
    }
    let pipeline = gst::parse::launch(&description)
        .context("no se pudo construir el pipeline; comprueba los plugins de GStreamer")?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow!("GStreamer no devolvió un pipeline"))?;
    if uses_pipewire {
        guard_screen_upload(&pipeline)?;
        timestamp_screen_frames(&pipeline)?;
    }
    if matches!(output, Output::Preview | Output::Interactive) {
        return Ok(pipeline);
    }
    let sink = pipeline.by_name("output").context("falta la salida del pipeline")?;
    match output {
        Output::Preview | Output::Interactive => unreachable!(),
        Output::Recording { temp, .. } => {
            let path = temp.path().to_str().context("la ruta de grabación no es UTF-8")?;
            sink.set_property("location", path);
        }
        Output::Stream { server, key } => {
            sink.set_property("host", &server.host);
            sink.set_property("port", i32::from(server.port));
            sink.set_property("application", &server.app);
            sink.set_property("stream", key);
        }
        Output::StreamAndRecording { server, key, temp, .. } => {
            sink.set_property("host", &server.host);
            sink.set_property("port", i32::from(server.port));
            sink.set_property("application", &server.app);
            sink.set_property("stream", key);
            let path = temp.path().to_str().context("la ruta de grabación no es UTF-8")?;
            pipeline.by_name("file_output")
                .context("falta la salida MP4 del pipeline")?
                .set_property("location", path);
        }
    }
    Ok(pipeline)
}

fn configure_preview(pipeline: &gst::Pipeline, frame: PreviewCallback) -> Result<()> {
    let sink = pipeline.by_name("preview").context("falta la salida de vista previa")?
        .downcast::<gstreamer_app::AppSink>().map_err(|_| anyhow!("la salida de vista previa no es un AppSink"))?;
    sink.set_callbacks(gstreamer_app::AppSinkCallbacks::builder().new_sample(move |sink| {
        let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
        let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
        let pixels = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
        let [width, height] = PREVIEW_SIZE;
        if pixels.size() == width * height * 4 {
            frame(pixels.as_slice().to_vec());
        }
        Ok(gst::FlowSuccess::Ok)
    }).build());
    Ok(())
}

pub(crate) async fn select_screen(portal: &Screencast, session: &Session<Screencast>, source: CaptureSource) -> Result<(OwnedFd, u32)> {
    let (fd, node, _) = select_screen_with_token(portal, session, source, None).await?;
    Ok((fd, node))
}

pub(crate) async fn select_screen_with_token(
    portal: &Screencast,
    session: &Session<Screencast>,
    source: CaptureSource,
    restore_token: Option<&str>,
) -> Result<(OwnedFd, u32, Option<String>)> {
    let requested = match source {
        CaptureSource::Any => SourceType::Monitor | SourceType::Window,
        CaptureSource::Window => SourceType::Window.into(),
        CaptureSource::Monitor => SourceType::Monitor.into(),
    };
    let sources = portal.available_source_types().await? & requested;
    ensure!(!sources.is_empty(), "el portal no ofrece el tipo de captura solicitado");
    let mut options = SelectSourcesOptions::default()
        .set_sources(sources)
        .set_multiple(false)
        .set_persist_mode(PersistMode::ExplicitlyRevoked);
    if let Some(token) = restore_token.filter(|t| !t.is_empty()) {
        options = options.set_restore_token(token);
    }
    if portal.available_cursor_modes().await.is_ok_and(|modes| modes.contains(CursorMode::Embedded)) {
        options = options.set_cursor_mode(CursorMode::Embedded);
    }
    portal.select_sources(session, options).await?.response()?;
    let streams = portal.start(session, None, Default::default()).await?.response()?;
    let new_token = streams.restore_token().map(ToOwned::to_owned);
    let node = streams.streams().first().context("no se seleccionó pantalla ni ventana")?.pipe_wire_node_id();
    let fd = portal.open_pipe_wire_remote(session, Default::default()).await?;
    Ok((fd, node, new_token))
}

async fn capture(
    pipeline: &gst::Pipeline,
    streaming: bool,
    recording: Option<&RecordingSink>,
    source: CaptureSource,
    stop: Option<oneshot::Receiver<()>>,
) -> Result<Option<CaptureEnd>> {
    let stop = async {
        if let Some(stop) = stop {
            let _ = stop.await;
        } else {
            let mut interrupt = signal(SignalKind::interrupt())?;
            let mut terminate = signal(SignalKind::terminate())?;
            tokio::select! {
                _ = interrupt.recv() => (),
                _ = terminate.recv() => (),
            }
        }
        Ok::<(), std::io::Error>(())
    };
    tokio::pin!(stop);
    let setup = async {
        let portal = screencast_portal().await?;
        let session = portal.create_session(Default::default()).await?;
        Ok::<_, anyhow::Error>((portal, session))
    };
    let (portal, session) = tokio::select! {
        result = setup => result?,
        stopped = &mut stop => { stopped?; return Ok(None); }
    };
    let result = async {
        let mut closed = session.receive_closed().await?;
        let (fd, node) = tokio::select! {
            screen = select_screen(&portal, &session, source) => screen.context("no se pudo iniciar la captura desde el portal")?,
            _ = closed.next() => return Ok(None),
            stopped = &mut stop => { stopped?; return Ok(None); }
        };
        let screen = pipeline.by_name("screen").context("falta la fuente de captura")?;
        screen.set_property("fd", fd.as_raw_fd());
        screen.set_property("path", node.to_string());
        let stop_capture = async {
            tokio::select! {
                _ = &mut stop => (),
                _ = closed.next() => (),
            }
        };
        play(pipeline, stop_capture, streaming, recording).await.map(Some)
    }
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(1), session.close()).await;
    result
}

pub(crate) async fn screencast_portal() -> Result<Screencast> {
    // Cada captura tiene su propio runtime; no reutilizar la conexión global
    // de ashpd, cuyo lector deja de funcionar al terminar la primera captura.
    let connection = ashpd::zbus::Connection::session().await.context("no se pudo abrir el bus de sesión")?;
    Screencast::with_connection(connection).await.context("no está disponible el portal de captura del escritorio")
}

enum CaptureEnd {
    Finished,
    Interrupted(anyhow::Error),
}

async fn play(
    pipeline: &gst::Pipeline,
    stop: impl Future<Output = ()>,
    streaming: bool,
    recording: Option<&RecordingSink>,
) -> Result<CaptureEnd> {
    let bus = pipeline.bus().context("el pipeline no tiene bus de mensajes")?;
    let mut messages = bus.stream_filtered(&[gst::MessageType::Eos, gst::MessageType::Error]);
    let result = async {
        if let Err(state_error) = pipeline.set_state(gst::State::Playing) {
            let error = match tokio::time::timeout(Duration::from_millis(100), messages.next()).await {
                Ok(Some(message)) if matches!(message.view(), gst::MessageView::Error(_)) => output_error(&message, streaming),
                _ => state_error.into(),
            };
            return Err(error).context("no se pudo arrancar el pipeline multimedia");
        }
        eprintln!("Pulsa Ctrl+C para cerrar la salida.");
        let initial_message = tokio::select! {
            message = messages.next() => message.context("el pipeline terminó sin confirmar el cierre de la salida")?,
            _ = stop => return drain(pipeline, &mut messages, streaming, recording).await.map(|()| CaptureEnd::Finished),
        };
        match initial_message.view() {
            gst::MessageView::Eos(_) => {
                if let Some(recording) = recording {
                    wait_for_filesink_eos(&recording.eos).await?;
                }
                Ok(CaptureEnd::Finished)
            }
            gst::MessageView::Error(_) if from_screen(&initial_message) => {
                let error = output_error(&initial_message, streaming);
                drain(pipeline, &mut messages, streaming, recording).await
                    .with_context(|| format!("{error}; tampoco se pudo finalizar la salida"))?;
                Ok(CaptureEnd::Interrupted(error))
            }
            gst::MessageView::Error(_) if streaming && recording.is_some() => {
                let error = output_error(&initial_message, streaming);
                let Some(recording) = recording else { unreachable!() };
                finalize_recording(pipeline, recording.mux, &recording.eos).await
                    .with_context(|| format!("{error}; tampoco se pudo cerrar la grabación"))?;
                Ok(CaptureEnd::Interrupted(error))
            }
            _ => Err(output_error(&initial_message, streaming)),
        }
    }
    .await;
    if result.is_err() {
        pipeline.send_event(gst::event::FlushStart::new());
    }
    let stopped = pipeline.set_state(gst::State::Null);
    let end = result?;
    stopped.context("no se pudo detener el pipeline multimedia")?;
    Ok(end)
}

async fn drain(
    pipeline: &gst::Pipeline,
    messages: &mut (impl futures_util::Stream<Item = gst::Message> + Unpin),
    streaming: bool,
    recording: Option<&RecordingSink>,
) -> Result<()> {
    let inputs: Vec<_> = ["video_input", "audio_input_0", "audio_input_1"]
        .iter()
        .filter_map(|name| pipeline.by_name(name)?.static_pad("sink"))
        .collect();
    // Inyectar EOS después de las fuentes permite cerrar el mux incluso si
    // PipeWire ya perdió el nodo. Enviar EOS no debe bloquear el temporizador.
    std::thread::spawn(move || {
        for pad in inputs {
            pad.send_event(gst::event::Eos::new());
        }
    });
    if let Some(recording) = recording {
        return wait_for_filesink_eos(&recording.eos).await;
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(message) = messages.next().await {
            match message.view() {
                gst::MessageView::Eos(_) => return Ok(()),
                gst::MessageView::Error(_) if from_screen(&message) => (),
                _ => return Err(output_error(&message, streaming)),
            }
        }
        bail!("el pipeline terminó sin confirmar el cierre de la salida")
    })
    .await
    .context("se agotó el tiempo al cerrar la salida")?
}

fn from_screen(message: &gst::Message) -> bool {
    message.src().is_some_and(|source| matches!(source.name().as_str(), "screen" | "screen_upload"))
}

fn output_error(message: &gst::Message, streaming: bool) -> anyhow::Error {
    let source = message.src().map(|src| src.name()).unwrap_or_default();
    if let gst::MessageView::Error(error) = message.view()
        && !streaming
    {
        return anyhow!("falló {source}: {}", error.error());
    }
    // Algunos errores que devuelve el servidor contienen la URL o la clave.
    anyhow!("falló {source} durante la emisión; comprueba la captura, los dispositivos y el destino RTMP")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requiere un portal de captura en el bus de sesión"]
    fn consecutive_capture_workers_can_both_talk_to_the_portal() -> Result<()> {
        let connect = || {
            tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
                tokio::time::timeout(Duration::from_secs(3), async {
                    let portal = screencast_portal().await?;
                    assert!(!portal.available_source_types().await?.is_empty());
                    Ok::<_, anyhow::Error>(portal.connection().unique_name().context("sin nombre de conexión")?.to_owned())
                }).await?
            })
        };
        assert_ne!(connect()?, connect()?);
        Ok(())
    }

    #[test]
    fn screencast_accepts_drm_backed_frames_but_not_raw_upload_caps() -> Result<()> {
        gst::init()?;
        let directory = tempfile::tempdir()?;
        let output = record_output(&directory.path().join("capture.mp4"))?;
        let pipeline = build_pipeline(&Config::default(), &output, VideoInput::Screen, &[], true)?;
        let source = pipeline.by_name("screen").context("falta la fuente PipeWire")?;
        let source_pad = source.static_pad("src").context("falta el pad de vídeo")?;
        for caps in [
            "video/x-raw(memory:DMABuf),format=DMA_DRM,drm-format=AR24,width=1906,height=1034,framerate=0/1",
            "video/x-raw(memory:DMABuf),format=DMA_DRM,drm-format=XR24",
        ] {
            let caps: gst::Caps = caps.parse()?;
            assert!(source_pad.peer_query_caps(Some(&caps)).can_intersect(&caps), "{caps}");
        }
        let raw: gst::Caps = "video/x-raw,format=BGRA,width=1906,height=1034,framerate=0/1".parse()?;
        assert!(
            !source_pad.peer_query_caps(Some(&raw)).can_intersect(&raw),
            "admitir memoria de CPU permite que glupload use la ruta Raw Data para un DMA-BUF lineal"
        );
        Ok(())
    }

    #[test]
    fn startup_failure_reports_the_element_error_from_the_bus() -> Result<()> {
        gst::init()?;
        let directory = tempfile::tempdir()?;
        let missing = directory.path().join("missing.raw");
        let pipeline = gst::parse::launch("filesrc name=capture_probe ! fakesink")?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow!("no se creó el pipeline de prueba"))?;
        let source = pipeline.by_name("capture_probe").context("falta la fuente de prueba")?;
        source.set_property("location", missing.to_str().unwrap());
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(play(&pipeline, std::future::pending(), false, None));
        let Err(error) = result else { panic!("no se puede abrir una fuente inexistente") };

        assert!(format!("{error:#}").contains("capture_probe"), "{error:#}");
        Ok(())
    }

    #[test]
    fn configures_rtmp_and_rtmps_sinks() -> Result<()> {
        gst::init()?;
        for (scheme, expected_port) in [("rtmp", 1935), ("rtmps", 443)] {
            let output = Output::Stream {
                server: parse_url(&format!("{scheme}://127.0.0.1/live"))?,
                key: "test".into(),
            };
            let pipeline = build_pipeline(&Config::default(), &output, VideoInput::Synthetic("videotestsrc"), &[], false)?;
            let sink = pipeline.by_name("output").context("falta la salida RTMP")?;
            assert_eq!(sink.property::<i32>("port"), expected_port);
            let location = sink.property::<String>("location");
            assert!(location.starts_with(&format!("{scheme}://127.0.0.1")));
            assert!(location.ends_with("/live/test"));
        }
        Ok(())
    }

    #[test]
    fn preview_only_delivers_pixels_without_an_encoded_output() -> Result<()> {
        gst::init()?;
        let pipeline = build_pipeline(
            &Config::default(),
            &Output::Preview,
            VideoInput::Synthetic("videotestsrc num-buffers=4 ! video/x-raw,framerate=10/1"),
            &[],
            true,
        )?;
        let frame_size = std::sync::Arc::new(parking_lot::Mutex::new(None));
        let frames = frame_size.clone();
        configure_preview(&pipeline, Box::new(move |frame| *frames.lock() = Some(frame.len())))?;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(play(&pipeline, async { tokio::time::sleep(Duration::from_secs(2)).await }, false, None))?;
        assert_eq!(*frame_size.lock(), Some(PREVIEW_SIZE[0] * PREVIEW_SIZE[1] * 4));
        assert!(pipeline.by_name("mux").is_none());
        Ok(())
    }

    #[test]
    fn preview_limits_high_rate_frames_before_the_preview_branch() -> Result<()> {
        gst::init()?;
        let pipeline = build_pipeline(
            &Config::default(),
            &Output::Preview,
            VideoInput::Synthetic("videotestsrc is-live=true num-buffers=60 ! video/x-raw,framerate=60/1"),
            &[],
            true,
        )?;
        let imported_frames = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = imported_frames.clone();
        let pad = pipeline.by_name("frames").and_then(|tee| tee.static_pad("sink"))
            .context("falta la entrada de vídeo compartida")?;
        pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
            counted.fetch_add(1, Ordering::Relaxed);
            gst::PadProbeReturn::Ok
        }).context("no se pudo contar los fotogramas")?;
        tokio::runtime::Builder::new_current_thread().enable_all().build()?
            .block_on(play(&pipeline, std::future::pending(), false, None))?;
        let count = imported_frames.load(Ordering::Relaxed);
        assert!((10..=16).contains(&count), "se procesaron {count} fotogramas para 1 segundo de vista previa");
        Ok(())
    }

    #[test]
    fn retains_the_recording_if_the_destination_appears_during_capture() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let destination = directory.path().join("recording.mp4");
        let Output::Recording { temp, .. } = record_output(&destination)? else { unreachable!() };
        let recovery = temp.path().to_owned();
        std::fs::write(&recovery, b"new recording")?;
        std::fs::write(&destination, b"existing recording")?;

        assert!(save_recording(&destination, temp).is_err());
        assert_eq!(std::fs::read(destination)?, b"existing recording");
        assert_eq!(std::fs::read(recovery)?, b"new recording");
        Ok(())
    }

    #[test]
    fn can_stop_when_the_rtmp_peer_never_answers_the_handshake() -> Result<()> {
        gst::init()?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let output = Output::Stream {
            server: parse_url(&format!("rtmp://{}/live", listener.local_addr()?))?,
            key: "test".into(),
        };
        let pipeline = build_pipeline(&Config::default(), &output, VideoInput::Synthetic("videotestsrc is-live=true"), &[], false)?;
        let sink = pipeline.by_name("output").context("falta la salida RTMP")?;
        sink.set_property("timeout", 1_u32);
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(play(&pipeline, async { tokio::time::sleep(Duration::from_millis(100)).await }, true, None));
        assert!(result.is_err(), "un receptor que no responde no puede confirmar el cierre");
        assert_eq!(pipeline.current_state(), gst::State::Null);
        Ok(())
    }

    #[test]
    #[ignore = "requiere un equipo con codificación H.264 por VA-API"]
    fn recording_uses_working_hardware_encoder() -> Result<()> {
        gst::init()?;
        let directory = tempfile::tempdir()?;
        let output = record_output(&directory.path().join("hardware.mp4"))?;
        let pipeline = build_pipeline(
            &Config::default(),
            &output,
            VideoInput::Synthetic("videotestsrc num-buffers=8"),
            &[],
            false,
        )?;
        assert!(
            pipeline.by_name("encoder").is_some_and(|element| {
                element.factory().is_some_and(|factory| factory.name() == "vah264enc")
            }),
            "un dispositivo VA-API funcional debe usarse en vez de x264"
        );
        let recorded_video = track_recorded_video(&pipeline, "mux")?;
        tokio::runtime::Builder::new_current_thread().enable_all().build()?
            .block_on(play(&pipeline, std::future::pending(), false, None))?;
        let Output::Recording { temp, .. } = output else { unreachable!() };
        assert!(recorded_video.load(Ordering::Relaxed));
        assert!(std::fs::read(temp.path())?.windows(4).any(|atom| atom == b"moov"));
        Ok(())
    }

    #[test]
    fn writes_a_finalized_mp4_with_h264_and_aac() -> Result<()> {
        gst::init()?;
        let directory = tempfile::tempdir()?;
        let destination = directory.path().join("recording.mp4");
        let output = record_output(&destination)?;
        let mut config = Config::default();
        config.output.encoder = crate::config::EncoderKind::H264Software;
        config.video.width = 320;
        config.video.height = 180;
        let pipeline = build_pipeline(
            &config,
            &output,
            VideoInput::Synthetic("videotestsrc is-live=true ! video/x-raw,framerate=10/1"),
            &[("audiotestsrc is-live=true freq=440", 1.0), ("audiotestsrc is-live=true freq=880", 0.5)],
            true,
        )?;
        let preview = std::sync::Arc::new(parking_lot::Mutex::new(None));
        let frames = preview.clone();
        configure_preview(&pipeline, Box::new(move |frame| *frames.lock() = Some(frame)))?;
        let recorded_video = track_recorded_video(&pipeline, "mux")?;
        assert_eq!(
            pipeline.by_name("encoder").and_then(|element| element.factory())
                .context("falta el codificador H.264")?.name(),
            "x264enc",
        );
        assert!(!recorded_video.load(Ordering::Relaxed));
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(play(&pipeline, async { tokio::time::sleep(Duration::from_millis(750)).await }, false, None))?;

        let Output::Recording { temp, .. } = output else { unreachable!() };
        let mp4 = std::fs::read(temp.path())?;
        assert!(recorded_video.load(Ordering::Relaxed));
        assert_eq!(preview.lock().as_ref().map(Vec::len), Some(PREVIEW_SIZE[0] * PREVIEW_SIZE[1] * 4));
        for atom in [b"ftyp", b"moov", b"avc1", b"mp4a"] {
            assert!(mp4.windows(4).any(|bytes| bytes == atom), "falta {atom:?}");
        }
        assert!(!destination.exists(), "la grabación no se debe publicar antes de terminar");
        save_recording(&destination, temp)?;
        assert_eq!(std::fs::read(destination)?, mp4);
        Ok(())
    }

    #[test]
    fn filesink_eos_is_reported_after_recording_ends() -> Result<()> {
        gst::init()?;
        let directory = tempfile::tempdir()?;
        let output = record_output(&directory.path().join("eos.mp4"))?;
        let mut config = Config::default();
        config.output.encoder = crate::config::EncoderKind::H264Software;
        config.video.width = 320;
        config.video.height = 180;
        let pipeline = build_pipeline(
            &config,
            &output,
            VideoInput::Synthetic("videotestsrc num-buffers=5 ! video/x-raw,framerate=10/1"),
            &[],
            false,
        )?;
        let eos = track_filesink_eos(&pipeline, "output")?;
        tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
            assert!(pipeline.set_state(gst::State::Playing).is_ok());
            tokio::time::sleep(Duration::from_millis(800)).await;
            assert!(pipeline.set_state(gst::State::Null).is_ok());
            Ok::<(), anyhow::Error>(())
        })?;
        assert!(eos.load(Ordering::Relaxed), "el filesink no recibió el EOS");
        Ok(())
    }

    #[test]
    fn finalizing_the_recording_branch_writes_the_mp4() -> Result<()> {
        gst::init()?;
        let directory = tempfile::tempdir()?;
        let output = record_output(&directory.path().join("finalize.mp4"))?;
        let mut config = Config::default();
        config.output.encoder = crate::config::EncoderKind::H264Software;
        config.video.width = 320;
        config.video.height = 180;
        let pipeline = build_pipeline(
            &config,
            &output,
            VideoInput::Synthetic("videotestsrc is-live=true ! video/x-raw,framerate=10/1"),
            &[("audiotestsrc is-live=true", 1.0)],
            false,
        )?;
        let eos = track_filesink_eos(&pipeline, "output")?;
        tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
            assert!(pipeline.set_state(gst::State::Playing).is_ok());
            tokio::time::sleep(Duration::from_millis(300)).await;
            finalize_recording(&pipeline, "mux", &eos).await?;
            assert!(pipeline.set_state(gst::State::Null).is_ok());
            Ok::<(), anyhow::Error>(())
        })?;
        let Output::Recording { temp, .. } = output else { unreachable!() };
        let mp4 = std::fs::read(temp.path())?;
        for atom in [b"ftyp", b"moov", b"avc1", b"mp4a"] {
            assert!(mp4.windows(4).any(|bytes| bytes == atom), "falta {atom:?}");
        }
        Ok(())
    }

    #[test]
    fn stream_and_record_output_validates_key_and_destination() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("combo.mp4");
        assert!(
            stream_and_record_output("rtmp://127.0.0.1/live", "", &path).is_err(),
            "la emisión combinada necesita una clave"
        );
        std::fs::write(&path, b"existing")?;
        assert!(
            stream_and_record_output("rtmp://127.0.0.1/live", "test", &path).is_err(),
            "la grabación combinada no puede pisar un MP4 existente"
        );
        let fresh = directory.path().join("fresh.mp4");
        let Output::StreamAndRecording { destination, .. } =
            stream_and_record_output("rtmp://127.0.0.1/live", "test", &fresh)?
        else {
            panic!("se esperaba una salida combinada");
        };
        assert_eq!(destination, fresh);
        Ok(())
    }

    #[test]
    fn combined_pipeline_encodes_once_and_feeds_both_muxers() -> Result<()> {
        gst::init()?;
        let directory = tempfile::tempdir()?;
        let output = stream_and_record_output(
            "rtmp://127.0.0.1/live",
            "test",
            &directory.path().join("combo.mp4"),
        )?;
        let mut config = Config::default();
        config.output.encoder = crate::config::EncoderKind::H264Software;
        config.video.width = 320;
        config.video.height = 180;
        let pipeline = build_pipeline(
            &config,
            &output,
            VideoInput::Synthetic("videotestsrc is-live=true"),
            &[("audiotestsrc is-live=true", 1.0)],
            false,
        )?;

        let encoder = pipeline.by_name("encoder").context("falta el codificador")?;
        assert_eq!(encoder.factory().context("sin fábrica")?.name(), "x264enc");
        let stream_mux = pipeline.by_name("mux").context("falta el mux RTMP")?;
        assert!(stream_mux.static_pad("video").is_some());
        assert!(stream_mux.static_pad("audio").is_some());
        let file_mux = pipeline.by_name("file_mux").context("falta el mux MP4")?;
        assert!(file_mux.static_pad("video_0").is_some());
        assert!(file_mux.static_pad("audio_0").is_some());
        assert_eq!(
            pipeline.by_name("video_encoded").context("falta el tee de vídeo")?.src_pads().len(),
            2
        );
        assert_eq!(
            pipeline.by_name("audio_encoded").context("falta el tee de audio")?.src_pads().len(),
            2
        );
        let file_sink = pipeline.by_name("file_output").context("falta el filesink")?;
        assert!(file_sink.property::<String>("location").contains(".midulive-"));
        let rtmp = pipeline.by_name("output").context("falta el rtmp2sink")?;
        assert_eq!(rtmp.property::<i32>("port"), 1935);
        Ok(())
    }

    #[test]
    #[ignore = "requiere un receptor RTMP local en rtmp://127.0.0.1:$MIDULIVE_TEST_RTMP_PORT/live/test"]
    fn combined_records_and_publishes_at_once() -> Result<()> {
        gst::init()?;
        let port: u16 = std::env::var("MIDULIVE_TEST_RTMP_PORT")?.parse()?;
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("combined.mp4");
        let output = stream_and_record_output(
            &format!("rtmp://127.0.0.1:{port}/live"),
            "test",
            &path,
        )?;
        let mut config = Config::default();
        config.output.encoder = crate::config::EncoderKind::H264Software;
        config.video.width = 320;
        config.video.height = 180;
        let pipeline = build_pipeline(
            &config,
            &output,
            VideoInput::Synthetic("videotestsrc is-live=true"),
            &[("audiotestsrc is-live=true", 1.0)],
            false,
        )?;
        let recording = RecordingSink {
            mux: "file_mux",
            eos: track_filesink_eos(&pipeline, "file_output")?,
        };
        let recorded_video = track_recorded_video(&pipeline, "file_mux")?;
        let end = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(play(
                &pipeline,
                async { tokio::time::sleep(Duration::from_secs(2)).await },
                true,
                Some(&recording),
            ))?;
        assert!(matches!(end, CaptureEnd::Finished));
        assert!(recorded_video.load(Ordering::Relaxed), "el MP4 no recibió vídeo");
        let Output::StreamAndRecording { destination, temp, .. } = output else {
            unreachable!()
        };
        save_recording(&destination, temp)?;
        let mp4 = std::fs::read(&destination)?;
        for atom in [b"ftyp", b"moov", b"avc1", b"mp4a"] {
            assert!(mp4.windows(4).any(|bytes| bytes == atom), "falta {atom:?}");
        }
        Ok(())
    }

    #[test]
    #[ignore = "requiere un receptor RTMP local en rtmp://127.0.0.1:$MIDULIVE_TEST_RTMP_PORT/live/test"]
    fn publishes_h264_and_aac_to_a_local_rtmp_receiver() -> Result<()> {
        gst::init()?;
        let port: u16 = std::env::var("MIDULIVE_TEST_RTMP_PORT")?.parse()?;
        let output = Output::Stream {
            server: parse_url(&format!("rtmp://127.0.0.1:{port}/live"))?,
            key: "test".into(),
        };
        let mut config = Config::default();
        config.video.width = 320;
        config.video.height = 180;
        let pipeline = build_pipeline(
            &config,
            &output,
            VideoInput::Synthetic("videotestsrc is-live=true"),
            &[("audiotestsrc is-live=true", 1.0)],
            false,
        )?;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(play(&pipeline, async { tokio::time::sleep(Duration::from_secs(2)).await }, true, None))
            .map(|_| ())
    }
}

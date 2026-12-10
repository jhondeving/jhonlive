# Portar la UI GPUI a Linux — Fase 0 (UI completa + preview + emisión/grabación)

**Fecha:** 2026-12-09
**Diseño:** `docs/superpowers/specs/2026-12-09-portar-ui-linux-design.md`
**Estado:** listo para ejecutar

## Resultado de la fase 0.0 (spike)

GPUI 0.10 compila y dibuja en niri/Wayland con el `gpui-pre` vendorizado:

- Crate aislada `/tmp/opencode/gpui-spike` con `gpui-kit = "0.10.0"` y el `[patch.crates-io]` del repo.
- `cargo run` abre la ventana, aplica el tema y pinta texto (`GPUI Linux OK`).
- Verificado con `grim` sobre la ventana enfocada.
- Dependencias de sistema presentes: `wayland-client`, `xkbcommon`, `xkbcommon-x11`, `xcb`, `freetype`, `fontconfig`.
- Compilación en frío ≈ 3 min; incremental ≈ 17 s.

Conclusión: el enfoque A (reutilizar `src/ui`) es viable. No hace falta el plan B.

## Objetivo de la fase 0

`midulive --gui` (y el arranque sin argumentos) abre la UI GPUI completa en Linux y desde ella:

1. Se ve el preview de la pantalla compartida.
2. «Emitir» conecta el primer destino RTMP/RTMPS habilitado.
3. «Grabar» escribe un MP4 finalizado.
4. Emitir y grabar a la vez comparten captura, codificador y audio; empezar una salida con la otra en marcha no reinicia el pipeline.
5. Parar una salida no corta la otra.
6. Los paneles de escenas, fuentes, mezclador, destinos y controles existen y reflejan el estado real de lo soportado.

## Arquitectura

```
src/main.rs
  Linux GUI  -> crate::ui::run()          (misma UI que macOS)
  Linux CLI  -> crate::linux::cli()       (--record / --stream / --import-obs)

src/ui/                                    (se compila en macOS y Linux)
        |
        v
crate::engine
  macOS: src/engine/*
  Linux: src/engine_linux/*  (alias con #[path], sin tocar los imports de la UI)

src/engine_linux
  core.rs       Engine, Stats, DestStats, DestState, FrameHealth, Levels
  session.rs    hilo dueño del pipeline: portal, captura, preview, salidas
  output.rs     ramas RTMP y MP4 dinámicas sobre el tee del codificador
  audio.rs      mezclador mínimo, volúmenes, vúmetros
  devices.rs    micrófonos, cámaras, pantallas y ventanas
  gpu.rs        diagnóstico Linux (VA-API / codificador en uso)
  enhanced.rs   EnhancedState (inactivo en fase 0)
  compositor.rs countdown_size (stub sin AppKit)
  rtmp.rs       tls_config() para Twitch/YouTube
  sys.rs        PixelBuffer RGBA + now_ns
```

La UI no cambia de API: `Engine` conserva los métodos y tipos que ya usa. Los módulos de la app que la UI importa (`twitch`, `youtube`, `logging`, `i18n`, `config`) se compilan también en Linux.

### Sesión de captura

Un único hilo `midulive-engine` posee el pipeline:

```
pipewiresrc -> glupload -> glcolorconvert -> gldownload -> tee frames
  frames. -> preview (appsink RGBA 1280x720, 15 fps)
  frames. -> [rama de codificación, se añade al empezar la primera salida]
```

- La rama de codificación se construye una vez (`videoconvert ! videoscale ! caps ! encoder ! h264parse`) y se enlaza al `tee` con un pad solicitado.
- La salida de vídeo codificada pasa por `tee encoded`; cada salida (stream, record) es un bin independiente enlazado a `encoded` y gobernado por su `valve`.
- Los bins de salida se añaden al pipeline cuando la salida arranca y se quitan tras su EOS. Así `rtmp2sink` solo conecta cuando se pide emitir y `filesink` solo abre el MP4 cuando se pide grabar.
- El audio se mezcla con `audiomixer` (micrófono y audio del sistema) y se codifica con `avenc_aac`; su `tee` alimenta las mismas ramas de salida.
- Al parar la última salida se retira también la rama de codificación para no gastar CPU en reposo.
- `Engine::new` no abre el portal: la captura empieza en el primer `set_preview_canvases` desde la UI. En tests (`cfg(test)` o `MIDULIVE_NO_CAPTURE=1`) no se abre.

### Salidas

- **Stream:** primer `Destination` con `enabled && !key.is_empty()` y `canvas == Main`. `flvmux streamable=true ! rtmp2sink` (o `scheme=rtmps`). `DestState::Connecting -> Live` cuando el sink pasa a PLAYING; `Failed(error)` en el bus.
- **Record:** `mp4mux ! filesink` a un `NamedTempFile` en el mismo directorio que el destino; al cerrar, `save_recording` publica el archivo de forma atómica (misma lógica que `linux.rs`).
- **Parada:** cerrar `valve`, enviar EOS al mux, esperar el EOS del `filesink` con timeout (5 s), desenlazar y quitar el bin. Si el stream falla, el MP4 se finaliza igual.
- **Bitrate/estado:** probe de bytes en el pad de vídeo codificado para `kbps`; `dropped_frames` cuenta buffers descartados en la cola de la rama.

### Preview

- `sys::PixelBuffer` Linux: `{ width, height, data: Arc<Vec<u8>> }` en RGBA.
- La UI en macOS sigue usando `paint_surface`; en Linux convierte el buffer a `image::Frame` y pinta con `Window::paint_image` (`RenderImage`), una copia por frame. Se optimiza en una fase posterior con DMA-BUF/GL.

## Tareas

### T1. Dependencias Linux y compilación de `src/ui`

**Archivos:** `Cargo.toml`, `src/main.rs`, `src/logging.rs`

1. Mover a `[target.'cfg(any(target_os = "macos", target_os = "linux"))'.dependencies]` (o duplicar en Linux): `arrayvec`, `async-channel`, `crossbeam-channel`, `getrandom`, `gpui-kit`, `image` (0.25, sin features extra), `rustix` (`event`), `rustls`, `sha2`, `webpki-roots`.
2. En Linux quitar `eframe` cuando la UI GPUI arranque; se conserva hasta que T6 esté listo (compilación intermedia).
3. `src/main.rs`: compilar `logging`, `twitch`, `youtube` y `ui` en Linux.
4. `src/logging.rs`: ruta de registro por plataforma — macOS `~/Library/Logs/Midulive/midulive.log`; Linux `${XDG_STATE_HOME:-~/.local/state}/midulive/midulive.log`. Crear el directorio.
5. `cargo check --locked` en Linux y `cargo check --locked --target aarch64-apple-darwin` no disponible: validar macOS solo con `cargo check` en un runner macOS si existe; si no, no tocar ramas macOS y confiar en CI.

**Prueba:** `cargo check --locked` compila `ui` en Linux (aún con errores esperados de tipos del motor macOS; se resuelven en T2/T3).

### T2. Capa `platform` para Linux

**Archivos:** `crates/platform/src/lib.rs`, nuevos `crates/platform/src/cg.rs` (cfg linux), `input.rs` (cfg linux), `process.rs` (cfg linux)

1. `cg::active_displays() -> Vec<u32>`: vacío (el portal decide la pantalla; niri no da IDs numéricos estables).
2. `cg::display_uuid(id) -> String`: vacío.
3. `input::has_permission() -> bool`: `false` (los botones extra del ratón no se soportan en fase 0; la UI lo muestra como no disponible).
4. `input::MouseButtonHook`: mismo API que macOS (`start`, `set_buttons`, `set_learning`) pero no captura nada; registra un aviso una vez.
5. `process::spawn_detached(name, work)`: hilo con nombre (misma semántica que el fallback macOS).
6. Tests: `MouseButtonHook::start` no entra en pánico y `has_permission` es estable.

**Prueba:** `cargo test -p midulive-platform --locked` en Linux.

### T3. Esqueleto de `engine_linux` con la API de la UI

**Archivos nuevos:** `src/engine_linux/{mod,sys,gpu,enhanced,compositor,audio,devices,core,rtmp}.rs`
**Archivos:** `src/main.rs`

1. `#[cfg(target_os = "linux")] #[path = "engine_linux/mod.rs"] mod engine;`
2. `mod.rs` expone `pub mod ...` y `pub use core::{Engine, Stats, DestStats, FrameHealth}; pub use output::DestState;`.
3. Copiar los tipos de `src/engine/gpu.rs` que usa la UI (`Renderer`, `Thermal`, `EncoderStatus`, `GpuStats`, `Level`, `Fix`, `Finding`, `diagnose`, `level`, `BUSY_PERCENT`). `Renderer` añade `Pending`/`Failed`; en Linux `diagnose` avisa si no hay VA-API o si el codificador es software, sin mencionar Metal.
4. `enhanced::EnhancedState` con las mismas variantes; en fase 0 siempre `None`.
5. `compositor::countdown_size` devuelve `None` en Linux (sin AppKit). La UI ya trata `None` como «no cambia el tamaño».
6. `rtmp::tls_config()` idéntico al de macOS (rustls + webpki-roots), reutilizado por `src/twitch/http.rs`.
7. `sys`: `now_ns()` y `PixelBuffer` Linux.
8. `core`: `Engine` con `Arc<Inner>`, `new`, todos los métodos que llama la UI con implementaciones neutras; `start_stream`/`start_record` devuelven error explícito «captura no iniciada» hasta T5/T6.
9. `audio::Mixer { mic: Arc<AudioInput> }` con `is_live()`; `Levels` con la misma forma que macOS.
10. Tests: `Engine::new` en `cfg(test)` no abre portal; `stats()` devuelve ceros; `levels()` devuelve silencio; `set_video`, `set_vertical`, `set_scene` no entran en pánico.

**Prueba:** `cargo test --locked engine_linux` pasa.

### T4. Dispositivos Linux

**Archivos:** `src/engine_linux/devices.rs`

1. `DeviceInfo { id, name }`, `DisplayInfo { id, uuid, width, height }`, `ShareableContent { displays, windows }` — mismos campos que macOS.
2. Micrófonos: `pactl -f json list sources`; filtrar `monitor == false`; `default_microphone` desde `pactl get-default-source`. Fallback si `pactl` no está: vector vacío.
3. Cámaras: `gst::DeviceMonitor` con `Gst::DeviceClass::Video/Source` y `Gst::DeviceClass::Audio/Source`; `DeviceInfo.id = device.name()`, `name = device.display_name()`.
4. Pantallas: `niri msg --json outputs`; `id` = índice estable en orden alfabético, `uuid` = nombre del output (`eDP-1`), `width/height` del modo actual. Fallback: una pantalla «Pantalla 1» 1920×1080.
5. Ventanas: `niri msg --json windows`; solo ventanas mapeadas, `id = window.id`, nombre = título (o app_id).
6. `list_shareable()` devuelve ambos; `list_microphones`, `default_microphone`, `list_cameras`.
7. Tests de parseo con JSON de ejemplo de `pactl` y `niri` en constantes; sin ejecutar procesos.

**Prueba:** `cargo test --locked devices` pasa.

### T5. Sesión de captura y preview

**Archivos nuevos:** `src/engine_linux/session.rs`, `src/engine_linux/output.rs`

1. `Session` con canal de comandos (`crossbeam_channel`): `StartPreview`, `StartStream(DestConfig)`, `StopStream`, `StartRecord(PathBuf)`, `StopRecord`, `ApplyAudio`, `Shutdown`.
2. Hilo dueño: `tokio` current-thread runtime; `linux::select_screen`/`capture` se extraen a funciones reutilizables o se duplican en `session.rs` con el mismo código del portal (evitar tocar `linux.rs`).
3. Pipeline base: captura + preview. `configure_preview` entrega `(width, height, RGBA)` por callback; `Engine` publica el último frame en `Mutex<[Option<PixelBuffer>; 2]>` (en fase 0 el mismo frame para ambos lienzos) y avisa por el canal de preview (`async_channel::bounded(1)`).
4. `set_preview_size` guarda el tamaño pedido; el preview se escala en la UI (el appsink queda en 1280×720).
5. `StartStream`/`StartRecord` envían el comando al hilo; el hilo añade el bin y responde con `Result` por un canal de respuesta.
6. Errores del bus se publican en `Inner.stream_error`/`record_error` y en `DestState::Failed`.
7. Tests: sin portal, construir el pipeline base con `videotestsrc` (patrón `VideoInput::Synthetic`) y comprobar que llegan frames al preview; el test queda `#[ignore]` si no hay GStreamer.

**Prueba:** `cargo test --locked session` y prueba manual con `MIDULIVE_NO_CAPTURE=0` en niri.

### T6. Emisión y grabación dinámicas

**Archivos:** `src/engine_linux/output.rs`, `session.rs`

1. `add_stream_branch(pipeline, tee, dest, tls) -> Branch`:
   - `queue ! valve name=stream_valve ! flvmux streamable=true ! rtmp2sink`.
   - Propiedades `host`, `port`, `application`, `stream`, `scheme` antes de enlazar.
   - Enlazar al `tee` con `request_pad_simple`.
2. `add_record_branch(pipeline, tee, path) -> Branch`: `queue ! valve ! mp4mux ! filesink location=...`.
3. `start_stream` abre la válvula y espera `DestState::Live` (sink en PLAYING) con timeout de 10 s; en error, cierra y quita la rama.
4. `stop_stream`: cierra válvula, envía EOS al `flvmux`, espera 5 s a que el sink termine, pone el bin a NULL y lo quita.
5. `stop_record`: cierra válvula, envía EOS al `mp4mux`, espera el EOS del `filesink`, quita el bin y publica el MP4 temporal al destino con `linux::save_recording` (extraer a función pública o duplicar).
6. Empezar a grabar con stream activo: solo añade la rama de grabación al tee existente; no toca RTMP. Viceversa igual.
7. Tests: pipeline sintético (`videotestsrc` + `audiotestsrc`) con dos ramas a `filesink` en `/tmp`; arrancar A, luego B, parar A, comprobar que B sigue escribiendo y que el MP4 de B tiene `moov`.

**Prueba:** test de integración con GStreamer; prueba manual con `ffmpeg -listen 1 -i rtmp://...` y `ffprobe` del MP4.

### T7. `Engine` real sobre la sesión

**Archivos:** `src/engine_linux/core.rs`

1. `new(config)`: crea canales, `Inner`, lanza el hilo `midulive-engine` (salvo `cfg(test)`/`MIDULIVE_NO_CAPTURE=1`), devuelve el receptor de preview.
2. `start_stream(config)`: valida destino habilitado con clave; envía comando; espera; actualiza `stream_started`.
3. `start_record(config)`: valida `record_dir`, crea `NamedTempFile`, envía comando, devuelve la ruta final.
4. `stop_stream`/`stop_record`: envían comando y esperan; `stop_record` devuelve el path si se guardó.
5. `stats()`: `streaming`, `recording`, segundos, `frames_encoded`, `frames_failed`, `total_kbps`, `dests`, `record_bytes` (tamaño del temporal), `record_error`, `cpu_percent`/`mem_mb` desde `/proc`, `gpu` (VA-API detectado), `encoders` (VA-API/H.264 software), `enhanced: None`.
6. `levels()`: del `level` de audio; `mic_live`/`system_live` según último buffer (<500 ms); `mic_clipping` si peak ≥ 1.0.
7. `apply_audio` actualiza volúmenes/mutes en caliente; `check_audio_devices` no-op; `restart_capture` no-op; `frame_health` `Missing` si no hay frame en 2 s, `Ok` si lo hay.
8. `shutdown`: para salidas, cierra el portal y el hilo; `wait_for_outputs` espera al hilo.
9. Tests unitarios de stats y niveles con valores inyectados; sin portal.

**Prueba:** `cargo test --locked engine_linux`.

### T8. Arranque de la UI completa en Linux

**Archivos:** `src/linux.rs`, `src/main.rs`, `src/linux_ui.rs`, `src/ui/mod.rs`

1. `linux::launch_window()` llama a `crate::ui::run()`; `--simple-ui` mantiene `linux_ui::run()` como fallback.
2. `ui::run()`: `TitlebarOptions` con `traffic_light_position` solo en macOS; en Linux `window_options()` sin semáforos. Usar `TitleBar::window_options()` si compila; si no, `WindowOptions::default()` con `window_bounds`.
3. `set_menus(cx)` solo macOS (Linux no tiene menú global); los atajos se registran igual.
4. `bind_keys`: comprobar que `cmd-*` se traduce a Ctrl en Linux; si no, añadir `secondary-*`/`ctrl-*` con `#[cfg]`.
5. `Shell::new`: no abrir portal en `cfg(test)`; en producción el preview arranca al primer `set_preview_canvases`.
6. Tests: `cargo test --locked` sigue pasando; smoke test Linux abre `Shell` con `MIDULIVE_NO_CAPTURE=1`, dibuja un frame y lo cierra.

**Prueba:** `cargo run` en niri abre la ventana de 1320×860 con la barra superior, preview y paneles.

### T9. Preview Linux con `RenderImage`

**Archivos:** `src/ui/main_view.rs`

1. En `PreviewView::paint`, rama macOS igual; rama Linux:
   ```rust
   #[cfg(target_os = "linux")]
   fn paint_frame(window: &mut Window, rect: Bounds<Pixels>, frame: crate::engine::sys::PixelBuffer) {
       let Some(image) = image::RgbaImage::from_raw(frame.width() as u32, frame.height() as u32, frame.to_vec()) else { return };
       let render = std::sync::Arc::new(RenderImage::new(image::Frame::new(image)));
       let _ = window.paint_image(rect, rect, Corners::default(), render, 0, false);
   }
   ```
2. Evitar reconstruir `RenderImage` si el frame no cambió (comparar `ImageId`/contador); fase 0 puede reconstruir cada frame.
3. `set_preview_size` sigue llamándose con el tamaño del rectángulo.
4. Añadir `image` a dependencias Linux.
5. Test: `PixelBuffer` de 2×2 se convierte en `RenderImage` con tamaño correcto (test unitario en `sys`).

**Prueba:** preview visible en la ventana a 15 fps.

### T10. Aislar el código macOS de la UI

**Archivos:** `src/ui/main_view.rs`, `src/ui/mod.rs`, `src/ui/gpu.rs`, `src/ui/settings.rs`, `src/ui/dialogs.rs`

1. `objc2::rc::autoreleasepool` en `MainView::tick`: solo macOS; en Linux llamar directamente.
2. `crate::engine::devices` y `platform` ya tienen API Linux (T2/T4).
3. `gpu::diagnose` y `gpu::status_item`: textos Linux («VA-API», «H.264 software») sin Metal.
4. `settings`: ocultar o deshabilitar en Linux las opciones no soportadas en fase 0 (botones extra del ratón, cámara como fuente, captura por ventana si el portal no la ofrece). Mostrar «No disponible en Linux» en vez de fingir.
5. `dialogs`: la lista de pantallas usa `list_shareable`; el portal sigue pidiendo la selección al arrancar. No abrir el diálogo de pantalla en Linux si el portal ya preguntó (fase 0: dejar que el portal decida y mostrar una sola pantalla).
6. Tests: `ui_tests` siguen macOS-only; nuevo `src/ui/smoke_tests_linux.rs` con `#[cfg(all(test, target_os = "linux"))]`.

**Prueba:** `cargo test --locked` en Linux compila y pasa el smoke test.

### T11. Verificación manual y documentación

**Archivos:** `README.md`, `docs/linux.md` (nuevo), `docs/superpowers/plans/2026-12-09-portar-ui-linux.md` (este archivo)

1. En niri: `cargo run --release --locked`; comprobar ventana, paneles, preview.
2. Emisión local: `ffmpeg -listen 1 -i rtmp://127.0.0.1:1935/live/test`; configurar destino `rtmp://127.0.0.1:1935/live` + clave `test`; emitir; comprobar vídeo y audio.
3. Grabación: pulsar «Grabar», esperar 5 s, parar; `ffprobe` del MP4 (H.264 + AAC, duración > 0).
4. Simultáneo: emitir, luego grabar, parar emisión, comprobar que el MP4 sigue creciendo; parar grabación; `ffprobe`.
5. Empezar a grabar y luego emitir; comprobar que el MP4 no se parte.
6. Documentar limitaciones de fase 0 y los pasos manuales.

**Criterio de aceptación:** los 6 puntos anteriores pasan y `cargo test --locked`, `cargo build --locked` y `cargo build --release --locked` terminan sin warnings.

## Riesgos

- **`rtmp2sink` dinámico:** añadir un sink a un pipeline en PLAYING puede fallar si el bin no se sincroniza. Mitigación: añadir el bin en PAUSED, enlazar, luego `set_state(PLAYING)` y abrir la válvula; probar con `ffmpeg -listen`.
- **Portal en el arranque:** la selección de pantalla es interactiva. Si el usuario cancela, la UI debe seguir abierta sin preview y permitir reintentar (`restart_capture`).
- **Preview por CPU:** 1280×720 RGBA a 15 fps ≈ 55 MB/s de copia; aceptable. Si el equipo va justo, bajar a 960×540 en `PREVIEW_SIZE`.
- **Paneles no soportados:** se muestran deshabilitados; nunca se finge que una función existe.
- **Regresión macOS:** todo lo nuevo va tras `#[cfg(target_os = "linux")]` salvo los cambios de `Cargo.toml` y `src/main.rs`, que se revisan con `cargo check` en macOS si hay runner.

## Fuera de la fase 0

Escenas/fuentes compuestas, mezclador por fuente, cámara/imagen/texto/cuenta atrás/navegador, multistream, canvas vertical codificado, Twitch/YouTube conectados, chat en el directo, Enhanced Broadcasting. Cada bloque tiene su fase en el diseño.

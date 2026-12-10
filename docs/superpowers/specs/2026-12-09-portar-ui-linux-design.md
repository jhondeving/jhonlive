# Portar la UI completa de Midulive a Linux — Diseño

**Fecha:** 2026-12-09
**Estado:** propuesto, pendiente de aprobación
**Referencia visual:** `docs/screenshot.png` (UI oficial de macOS)

## Intención

El binario Linux debe abrir la misma interfaz GPUI que la app de macOS, no la ventana mínima de `src/linux_ui.rs`. La captura de referencia muestra la barra superior, los lienzos horizontal y vertical, y los paneles de Escenas, Fuentes, Mezclador, Destinos y Controles.

La UI no se puede portar sola: `src/ui` habla con `src/engine`, y ese motor usa Metal, VideoToolbox, AVFoundation y APIs de macOS. El port consiste en reutilizar la UI y construir un motor Linux equivalente sobre GStreamer, con la misma API pública que consume la interfaz.

## Objetivos

- `midulive --gui` (y el arranque sin argumentos) abre la UI GPUI completa en Linux.
- Se conservan el layout, los paneles, los controles, el tema y los textos de la captura.
- La captura de pantalla por PipeWire/portal, el preview, la emisión RTMP/RTMPS y la grabación MP4 funcionan desde la UI.
- Grabar y emitir a la vez usa una sola captura y una sola codificación.
- El modelo de configuración (`src/config.rs`) se reutiliza tal cual: escenas, fuentes, destinos, audio y lienzo vertical.
- macOS sigue compilando y comportándose igual.

## No objetivos de la primera fase

- Cámara, fuentes de vídeo, imágenes, texto, cuenta atrás, navegador y chat en el directo.
- Multistream simultáneo y canvas vertical codificado.
- Twitch/YouTube conectados, Enhanced Broadcasting y chat combinado.
- Paridad exacta con los semáforos y el menú de macOS.
- Sustituir el backend `linux.rs` que ya funciona.

Estas funciones entran en fases posteriores; la fase 0 solo abre la UI completa y conecta lo que el backend Linux ya sabe hacer. Los módulos `src/twitch` y `src/youtube` se compilan en Linux porque la UI los importa, pero sus cuentas quedan inactivas (sin OAuth ni chat) hasta la fase 4.

## Restricciones

- **GPUI en Linux:** `gpui-kit` 0.10 y el `gpui-pre` vendorizado declaran soporte X11/Wayland. Hay que habilitar sus dependencias Linux y validar el arranque en niri.
- **Preview:** `Window::paint_surface` solo existe en macOS/iOS. En Linux el frame se convierte a `RenderImage` (BGRA) y se pinta con `paint_image`; supone una copia de CPU por frame en la fase 0.
- **Captura:** el portal xdg-desktop-portal sigue siendo la vía para pantalla/ventana; la selección es interactiva.
- **Una salida por sesión en fase 0:** como máximo un destino RTMP y una grabación, reutilizando el pipeline combinado ya implementado.
- **Sin `unsafe` en la app:** la app mantiene `#![forbid(unsafe_code)]`; cualquier FFI nueva vive en `crates/platform`.
- **CLI intacta:** `--record` y `--stream` sin ventana deben seguir funcionando.
- **i18n:** todos los textos nuevos pasan por `src/i18n.rs`.
- **Registro:** `logging` usa `~/Library/Logs`; en Linux se añade una ruta XDG (`$XDG_STATE_HOME/midulive` o `~/.local/state/midulive`).
- **Dependencias puras:** `src/twitch` y `src/youtube` usan `rustls`, `sha2`, `getrandom` y `async-channel`; esas dependencias pasan a estar disponibles también en Linux. `engine_linux::rtmp::tls_config()` reutiliza la configuración TLS para las APIs.

## Enfoques considerados

### A. Reutilizar `src/ui` y crear un motor Linux con la misma API (elegido)

Se habilita `src/ui` en Linux y se añade `src/engine_linux` (o un `engine` con submódulos cfg) que implementa la parte del motor que usa la UI. `linux.rs` aporta las primitivas de captura, pipeline, RTMP y grabación.

- **Ventajas:** misma UI, mismos componentes, mismos tests y misma configuración; una sola interfaz que mantener; las funciones nuevas llegan a macOS y Linux a la vez.
- **Coste:** el motor Linux es la mayor parte del trabajo; algunas partes de la UI tienen que aislarse con `#[cfg]` (preview, plataforma, GPU).

### B. UI GPUI nueva inspirada en la captura

Una UI Linux independiente que copia el layout y llama directamente a `linux.rs`.

- **Ventajas:** arranque más rápido y menos acoplamiento con macOS.
- **Coste:** duplica 14k líneas de UI, diverge del producto oficial y habrá que mantener dos interfaces.

### C. Rehacer la ventana Linux en egui

Mantener el stack actual de `linux_ui.rs` y reconstruir el layout con egui.

- **Ventajas:** es lo más rápido y no depende de GPUI en Linux.
- **Coste:** no sería la UI de la captura; menor fidelidad visual y estructura distinta.

Se elige **A** porque el objetivo es la UI completa del producto, no una imitación.

## Arquitectura

```
src/main.rs
  Linux + GUI  ->  ui::run()            (GPUI, misma UI que macOS)
  Linux + CLI  ->  linux::cli()         (--record / --stream, sin ventana)

src/ui/                                (se compila en macOS y Linux)
  MainView, Shell, PreviewView, paneles, ajustes, chat
        |
        v
crate::engine                          (fachada con la misma API)
  macOS: src/engine/*                  (Metal, VideoToolbox, AVFoundation)
  Linux: src/engine_linux/*            (GStreamer, PipeWire, PulseAudio)

src/engine_linux
  core.rs        Engine, Stats, DestStats, Levels, FrameHealth
  capture.rs     portal/PipeWire, cámaras, imágenes, vídeo
  compositor.rs  escenas y lienzos (fase 1)
  audio.rs       mezclador, volúmenes y niveles
  output.rs      RTMP/RTMPS, grabación MP4, multistream (fase 3)
  devices.rs     micrófonos, cámaras, pantallas y ventanas
  gpu.rs         diagnóstico VA-API o versión mínima
  sys.rs         PixelBuffer de preview (BGRA)
```

### Integración con la UI

- **Arranque:** `linux::launch_window()` pasa a llamar a `ui::run()`. `linux_ui.rs` se conserva temporalmente como fallback (`--simple-ui`) hasta que la UI completa sea estable.
- **Atajos:** los `cmd-*` de macOS se traducen al modificador equivalente en Linux (Ctrl). Los atajos de escenas y grabación se mantienen.
- **Título:** sin semáforos de macOS; se usa la decoración del sistema o una barra propia sin traffic lights.
- **Preview:** `PreviewView` pinta con `paint_surface` en macOS y con `paint_image`/`RenderImage` en Linux. El resto de la vista no cambia.
- **Plataforma:** se añaden shims Linux para `platform::cg` (pantallas), `platform::input` (ratón) y `platform::process` (OAuth/revoke).
- **GPU:** el panel de GPU usa un diagnóstico Linux mínimo (VA-API disponible, codificador en uso); no promete Metal.
- **Configuración:** se reutiliza `Config`; los campos que Linux aún no soporta se ignoran o se marcan como no disponibles, sin romper el archivo.

### Salidas dinámicas

La UI tiene botones independientes para emisión y grabación, y cualquiera de los dos puede empezar primero. Reconstruir el pipeline al pulsar el segundo cortaría la emisión o partiría la grabación, así que el motor Linux construye una sola vez las dos ramas y las abre o cierra con `valve`:

```
captura -> compositor -> codificador de vídeo -> tee -> valve_stream -> flvmux -> rtmp2sink
                                                   \-> valve_record -> mp4mux -> filesink

audio -> mezclador -> codificador de audio -> tee -> valve_stream_audio -> ...
                                                 \-> valve_record_audio -> ...
```

- `start_stream` configura el destino y abre `valve_stream`; `stop_stream` la cierra.
- `start_record` crea el MP4 temporal, configura `filesink` y abre `valve_record`; `stop_record` la cierra y espera el EOS del `filesink` para escribir el `moov`.
- Empezar a grabar mientras se emite no reconecta el RTMP; empezar a emitir mientras se graba no parte el MP4.
- Si no hay ninguna salida activa, las válvulas quedan cerradas y el codificador no recibe buffers; el preview sigue vivo.
- El `linux.rs` actual (`Output`, `run_session`) se conserva para la CLI y los tests; el pipeline interactivo vive en `engine_linux`.

### Flujo de la fase 0

1. `ui::run()` crea `Shell` y `Engine::new(config)`.
2. `Engine` arranca una captura PipeWire del monitor/ventana elegido y publica frames BGRA en el canal de preview.
3. `PreviewView` los convierte a `RenderImage` y los pinta.
4. `start_stream` toma el primer destino habilitado, configura `rtmp2sink` y abre su válvula.
5. `start_record` configura el MP4 temporal y abre la válvula de grabación.
6. Ambas salidas comparten captura, codificador y audio; no se reinicia el pipeline.
7. `stats`, `levels` y `DestStats` alimentan la barra de estado, los vúmetros y el panel de destinos.

## Fases

### Fase 0.0 — Spike de GPUI en niri

- Compilar una ventana GPUI mínima en Linux con `gpui-kit` (X11/Wayland) y abrirla en niri.
- Comprobar teclado, foco, cierre y que no hay dependencias de sistema que falten.
- Si el spike falla, se replantea el enfoque antes de tocar `src/ui`.

### Fase 0 — La UI completa se abre y lo básico funciona

- Habilitar `gpui-kit` en Linux y compilar `src/ui`.
- Crear `engine_linux` con la API que usa la UI; los métodos aún no soportados devuelven valores neutros.
- Implementar preview, `stats`, `start_stream`, `stop_stream`, `start_record`, `stop_record`, `levels` y el ciclo de vida.
- Enumerar micrófonos, cámaras y pantallas con GStreamer/PipeWire (`gst::DeviceMonitor`, `pactl` o `niri msg` como fallback).
- Shims de `platform` para Linux.
- `linux.rs` se reutiliza para el portal, el pipeline y la grabación.
- Prueba manual en niri: abrir la ventana, ver el preview, emitir a un receptor local y grabar MP4.
- Pruebas: unitarias del motor Linux y smoke test headless de la UI.

**Criterio de aceptación:** la ventana de la captura se abre en Linux con el layout completo; el preview funciona; emisión y grabación funcionan por separado y a la vez; `cargo test --locked` pasa.

### Fase 1 — Escenas, fuentes y compositor

- Compositor GStreamer (`compositor` o `glvideomixer`) con un branch por fuente.
- Fuentes: pantalla/ventana, color, imagen, texto y cuenta atrás.
- Layout, visibilidad, recorte, orden y transiciones.
- Dos lienzos (horizontal y vertical) con preview independiente.
- Cambio de escena en caliente.

### Fase 2 — Mezclador de audio

- Audio por fuente, micrófono y audio del sistema.
- Volumen, mute y vúmetros reales.
- Procesado de voz (si se mantiene) con un filtro Linux equivalente.

### Fase 3 — Destinos y multistream

- Un codificador por lienzo y fan-out a varios destinos.
- Estado y reconexión por destino.
- Canvas vertical por destino y bitrate por lienzo.
- Grabación desde el mismo codificador.

### Fase 4 — Resto de fuentes e integraciones

- Cámara, vídeo, navegador (WebKitGTK), chat en el directo.
- Twitch/YouTube, chat combinado y Enhanced Broadcasting.
- Paridad de ajustes y diagnóstico de GPU.

## Riesgos y mitigaciones

- **GPUI en Wayland/niri:** validar primero una ventana mínima GPUI en Linux. Si falla, el plan B es una UI GPUI nueva (enfoque B) sin tocar el motor.
- **Peso de la compilación:** GPUI añade muchas dependencias; se compila solo en el target Linux y se mide el tiempo de build.
- **Preview por CPU:** aceptable en 720p/1080p para la fase 0; se puede optimizar con DMA-BUF/GL más adelante.
- **Motores divergentes:** la API de `engine_linux` se mantiene intencionadamente pequña y cubierta por tests para que la UI no dependa de detalles de macOS.
- **Funciones no soportadas:** se muestran deshabilitadas o con un aviso, nunca se finge que funcionan.

## Decisiones pendientes del builder

- Módulo `engine_linux` separado o `src/engine` con submódulos cfg (se prefiere separado para no tocar el motor macOS).
- Mecanismo de enumeración de pantallas/ventanas en niri (`niri msg`, portal o ambos).
- Formato exacto del `PixelBuffer` Linux y su conversión a `RenderImage`.
- Si `--simple-ui` se queda como fallback o se elimina al estabilizar la fase 0.

## Aprobación

Este documento define el alcance y las fases. La implementación empieza por la fase 0 y no se considera terminada hasta que la ventana completa se abra en Linux y la emisión/grabación funcionen desde ella.

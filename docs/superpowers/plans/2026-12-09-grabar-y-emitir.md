# Grabar y emitir a la vez — Implementation Plan

> **Para el ejecutor:** ejecutar en modo nativo con TDD. El árbol de trabajo ya contiene el backend Linux sin commitear; no commitear ni cambiar de rama.

**Goal:** añadir un escenario que grabe un MP4 y emita por RTMP/RTMPS a la vez, con una sola captura y una sola codificación.

**Architecture:** `tee` después de `h264parse` y `aacparse`; una rama va a `flvmux ! rtmp2sink` y otra a `mp4mux ! filesink`. El MP4 se escribe en un temporal y se publica al terminar. La finalización del MP4 se detecta con una sonda EOS en el pad del `filesink`, para esperar el `moov` sin depender del cierre del RTMP.

**Tech Stack:** Rust, GStreamer 1.28, gst-rs 0.25, egui/eframe.

**Spec:** conversación del 2026-12-09 y este documento.

## Global Constraints

- Una sola captura de pantalla y un solo encoder de vídeo/audio.
- El MP4 no se publica hasta que el mux haya terminado; no se sobreescribe un archivo existente.
- Si la emisión falla después de empezar, se intenta finalizar y conservar el MP4 parcial.
- Los errores de emisión no muestran la URL ni la clave.
- Los escenarios actuales (preview, grabación, emisión) no cambian de comportamiento.

## Review Focus

- RTMP caído al arrancar: ¿se guarda el MP4 parcial o se pierde?
- Parada con RTMP lento: ¿el `moov` está presente y la parada no cuelga más de 10 s?
- Sin audio configurado: ¿el MP4 contiene solo la pista de vídeo?
- Ruta existente o servidor inválido: ¿falla antes de abrir el portal?
- EOS del `appsink` de preview: ¿no debe finalizar el MP4 antes de tiempo?

---

### Task 1: Salida combinada y topología del pipeline

**Files:**
- Modify: `src/linux.rs`

**Interfaces:**
- Produce: `Output::StreamAndRecording { server, key, destination, temp }`
- Produce: `pub(super) fn stream_and_record_output(server: &str, key: &str, path: &Path) -> Result<Output>`
- Consume: `record_output`, `stream_destination`, `build_pipeline`.

- [ ] **Step 1: escribir tests que fallen**
  - `stream_and_record_output_validates_key_and_destination`: clave vacía y archivo existente fallan.
  - `combined_pipeline_encodes_once_and_feeds_both_muxers`: con fuente sintética, un solo `encoder`, `mux` con pads `video`/`audio`, `file_mux` con `video_0`/`audio_0`, tee `video_encoded` con 2 ramas y `file_output` configurado.
- [ ] **Step 2: ejecutar y ver el fallo** (`cargo test --locked --lib linux::tests::combined -- --nocapture`; esperado: no existe la variante/función).
- [ ] **Step 3: implementar** la variante, el constructor y las ramas de descripción del pipeline.
- [ ] **Step 4: ejecutar** los tests nuevos y la suite.
- [ ] **Step 5: no commit** (el árbol contiene trabajo previo sin commitear; decisión registrada en el ledger).

### Task 2: Finalización y guardado del MP4

**Files:**
- Modify: `src/linux.rs`

**Interfaces:**
- Produce: `track_filesink_eos(pipeline, sink_name) -> Result<Arc<AtomicBool>>`
- Produce: `finalize_recording(pipeline, mux_name, eos) -> Result<()>`
- Consume: `Output::StreamAndRecording`, `track_recorded_video`.

- [ ] **Step 1: escribir tests que fallen**
  - `filesink_eos_is_reported_after_natural_eos`.
  - `finalizing_the_recording_branch_writes_the_mp4`: fuente `is-live=true`, reproducir 300 ms, enviar EOS directo al mux, esperar la sonda y comprobar `moov`.
  - `combined_records_and_publishes_at_once` (ignorado, receptor RTMP local): comprobar MP4 con `ftyp`/`moov`/`avc1` y vídeo grabado.
- [ ] **Step 2: ver fallo.**
- [ ] **Step 3: implementar** sonda EOS, espera acotada, cierre directo del mux y guardado combinado.
- [ ] **Step 4: ejecutar tests.**
- [ ] **Step 5: no commit.**

### Task 3: Interfaz de la ventana

**Files:**
- Modify: `src/linux_ui.rs`

**Interfaces:**
- Consume: `Action::StreamAndRecord`, `linux::stream_and_record_output`.
- Produce: botón «Grabar y emitir», estados de sesión.

- [ ] **Step 1: implementar** la acción, el botón (sección Emisión, usa la ruta de Grabación) y los textos de estado.
- [ ] **Step 2: compilar** y ejecutar la suite.
- [ ] **Step 3: no commit.**

### Task 4: Verificación real

- [ ] `cargo test --locked`.
- [ ] `cargo build --locked` y `cargo build --release --locked`.
- [ ] Lanzar el test ignorado combinado contra `ffmpeg -listen` y verificar el MP4 resultante (frames, duración, audio).
- [ ] Comprobar que la GUI compila con el botón nuevo.

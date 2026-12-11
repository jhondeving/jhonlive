# Contribuir a JhonLive

¡Gracias por tu interés en contribuir a **JhonLive**! Este proyecto es un estudio nativo de emisión en directo y grabación para Linux escrito en Rust (basado en [Midulive](https://github.com/midudev/midulive) bajo licencia GPL-3.0-only).

## Principios del proyecto

1. **Sin `unsafe`:** `#![forbid(unsafe_code)]` está activo en todo el crate. No se aceptan bloques `unsafe`.
2. **Cero warnings:** `cargo build` debe compilar con **0 warnings**.
3. **Rendimiento primero:** evita copias de frames en el *hot path* (`compositor.rs`, `session.rs`, `sources.rs`), respeta la entrega *zero-copy* a GStreamer y no bloquees el hilo de UI.
4. **Seguridad y privacidad:** nunca imprimas claves de emisión, tokens ni secretos en logs, errores o tests. Usa `sanitize_stream_error` / `sanitize_all_keys`.
5. **Respeto a la licencia GPL-3.0 y `NOTICE.md`:** mantén intactas las cabeceras de atribución y los archivos `LICENSE`, `NOTICE.md`, `TRADEMARKS.md` y `THIRD_PARTY_LICENSES.md`.

## Estructura del código

- `src/engine_linux/` — Motor nativo de Linux:
  - `compositor.rs` — Compositor SIMD con *dirty-check* y pool reutilizable de buffers BGRA.
  - `session.rs` — Pipeline GStreamer de salida (VA-API/NVENC/Vulkan/x264, `mp4mux faststart`, `rtmp2sink`, audio PipeWire/Pulse).
  - `sources.rs` — Captura PipeWire (DMA-BUF), V4L2, imágenes, vídeo, texto y fondos.
  - `encoders.rs` — Detección y sondeo cacheado de codificadores hardware.
  - `replay.rs` — Replay Buffer con límite estricto de RAM y exportación MP4 `faststart`.
  - `browser.rs` — Fuente de navegador web vía CDP en `127.0.0.1`.
- `src/ui/` — Interfaz de escritorio en GPUI (`main_view.rs`, `settings.rs`, `dialogs.rs`, `about.rs`, `mod.rs`).
- `src/config.rs` — Configuración persistente (`~/.config/JhonLive/config.json` con permisos `0600`).
- `src/rtmp_url.rs` — Validación y parseo de URLs RTMP/RTMPS.
- `src/obs_import.rs` — Importador de perfiles y escenas desde OBS Studio.

## Entorno de desarrollo

1. Instala las dependencias de tu distribución indicadas en [README.md](README.md#instalación-en-linux).
2. Compila en modo desarrollo:
   ```bash
   cargo build
   ```
3. Ejecuta las pruebas antes de abrir un Pull Request:
   ```bash
   cargo test --bin jhonlive -- engine:: config:: obs_import:: ui::linux_ui_tests::
   ```
4. Prueba en modo producción para validar rendimiento real:
   ```bash
   cargo run --release
   ```

## Cómo enviar cambios (Pull Requests)

1. Crea una rama descriptiva desde la rama principal (`feat/mi-mejora`, `fix/mi-correccion`, `perf/mi-optimizacion`).
2. Usa commits claros estilo *Conventional Commits* (`feat:`, `fix:`, `perf:`, `docs:`, `refactor:`).
3. Incluye tests unitarios o de integración cuando añadas funcionalidad o corrijas un bug.
4. Verifica que `cargo build` termina con **0 warnings** y los tests pasan en su totalidad.
5. Abre tu Pull Request explicando **qué cambia**, **por qué** y **cómo probarlo**.

## Licencia de las contribuciones

Al contribuir a JhonLive aceptas que tus aportes se publiquen bajo la misma licencia **GNU GPL-3.0-only** del proyecto.

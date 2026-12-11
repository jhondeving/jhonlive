<p align="center">
  <img src="resources/jhonlive.png" alt="JhonLive Logo" width="88" />
</p>

<h1 align="center">JhonLive</h1>

<p align="center">
  <strong>Estudio nativo de emisión en directo y grabación para Linux, escrito en Rust.</strong><br/>
  Aceleración por hardware (VA-API, NVENC, Vulkan) · Wayland & X11 · Doble lienzo 16:9 + 9:16.
</p>

<p align="center">
  <em>Based on <a href="https://github.com/midudev/midulive">Midulive</a> by midudev · GNU GPL-3.0-only</em>
</p>

<p align="center">
  <img src="docs/jhonlive-preview.png" alt="JhonLive 0.2.0 en Linux: barra lateral, dos lienzos y paneles en tarjetas" width="100%" />
</p>

**Novedades de la versión 0.2.0:** el estudio de Linux estrena barra lateral, vistas horizontal y vertical sin franja superior y cinco paneles inferiores en tarjetas redimensionables.

---

## Qué incluye

- **Multistream con una sola codificación:** YouTube, Twitch, Kick, Instagram, TikTok, X, Facebook y RTMP/RTMPS personalizado.
- **Lienzo Horizontal (16:9) + Vertical (9:16) simultáneos** compartiendo las mismas capturas.
- **Aceleración por hardware en Linux:** NVIDIA NVENC, Intel/AMD VA-API (`vapostproc + vah264enc`), Vulkan Video y respaldo `x264`.
- **Captura nativa:** PipeWire (DMA-BUF en GPU), cámaras V4L2, navegador web, texto, cuentas atrás, fondos con presets e importador de OBS (`--import-obs`).
- **Grabación MP4 `faststart`** (reproducción inmediata) + **Replay Buffer** con límite estricto de RAM.
- **Apariencia personalizable:** 5 paletas de color, tipografía, densidad y fondos de escenario en GPU.

---

## Instalación rápida en Linux

Compatible con **Arch / CachyOS / Manjaro**, **Ubuntu / Debian / Pop!_OS / Mint**, **Fedora / Nobara / Bazzite** y **openSUSE Tumbleweed** (PipeWire + GStreamer 1.22+).

```bash
git clone https://github.com/jhondeving/jhonlive.git
cd jhonlive
./install.sh
```

- `./install.sh --skip-deps` — compila e instala sin tocar paquetes del sistema.
- `./install.sh --system` — instala globalmente en `/usr/local`.
- `./uninstall.sh` — desinstala conservando tus escenas (`--purge` borra también `~/.config/JhonLive`).

Ejecuta `jhonlive` o ábrelo desde tu menú de aplicaciones.

---

## Rendimiento en Linux

Medido con `ps -o %cpu,rss,nlwp` en Arch/CachyOS Linux con Intel VA-API (`vapostproc+vah264enc`):

| | OBS Studio 33 *(ref.)* | Midulive macOS *(M4 Max)* | **JhonLive Linux** |
|---|---:|---:|---:|
| **CPU** | 37 % | 27 % | **30,3 %** |
| **RAM** | 1 579 MB | 659 MB | **99,5 MB** |
| **Hilos** | 131 | 46 | **49** |

---

## Contribuir

¿Quieres mejorar JhonLive? Consulta [CONTRIBUTING.md](CONTRIBUTING.md) para compilar, correr tests y enviar Pull Requests.

---

## Licencia y atribución

Distribuido bajo **GNU GPL-3.0-only** ([LICENSE](LICENSE), [NOTICE.md](NOTICE.md)).

> **Based on Midulive by midudev (https://github.com/midudev/midulive)**

- Copyright © 2026 Miguel Ángel Durán (midudev) · JhonLive Linux port & contributors.
- Proyecto independiente basado en el código de Midulive bajo GPL-3.0; no está afiliado ni respaldado oficialmente por Midulive ni por su autor.

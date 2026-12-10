<p align="center">
  <img src="docs/icon.png" width="128" height="128" alt="Midulive icon">
</p>

<h1 align="center">Midulive</h1>

<p align="center">
  <b>Go live everywhere at once. Native on macOS, light on your Mac.</b><br>
  A native alternative to OBS, written in Rust.
</p>

<p align="center">
  <a href="https://github.com/midudev/midulive/releases/latest"><b>Download for macOS</b></a>
  &nbsp;·&nbsp;
  <a href="docs/GUIDE.md">Guide</a>
  &nbsp;·&nbsp;
  <a href="docs/DEVELOPMENT.md">Build from source</a>
</p>

<p align="center">
  <img src="docs/screenshot.png" alt="Midulive with a horizontal and a vertical canvas, streaming to YouTube, Twitch, Kick and TikTok">
</p>

## Features

- **Multistream** to YouTube, Twitch, Kick, Instagram, TikTok, X or any RTMP server. Encoded once, sent everywhere; a dropped destination reconnects on its own.
- **Horizontal and vertical at the same time**: a second 9:16 canvas with its own layout for TikTok, Instagram and YouTube Shorts.
- **Twitch and YouTube built in**: sign in and the stream key sets itself. Both chats in one panel, stream title and category without leaving the app, Twitch Enhanced Broadcasting.
- **Sources**: screen, window, camera, mic, images, video, text, countdowns, web pages and on-screen chat.
- **Camera background removal** without a green screen, on the Neural Engine.
- **Recording** to MP4 straight from the stream, no second encode. The file stays playable even if your Mac loses power.
- **Built for long streams**: adaptive bitrate when your upload struggles, and cameras, mics and captures that recover by themselves.
- In **English and Spanish**.

## Light by design

Midulive vs OBS Studio, streaming the same scene (4K screen, 4K camera, microphone and a web overlay):

|                    | Midulive     | OBS Studio 33 | Midulive uses |
| ------------------ | ------------ | ------------- | ------------- |
| CPU (one core)     | **27 %**     | 37 %          | 27 % less     |
| Memory             | **659 MB**   | 1,579 MB      | 58 % less     |
| GPU time           | **73 ms/s**  | 120 ms/s      | 39 % less     |
| Threads            | **46**       | 131           | 65 % less     |

<sub>Apple M4 Max. H.264 1080p30 at 6000 kbps CBR, hardware encoder, to a local RTMP server; average of 60 s. OBS Studio 33.0.3 with the OpenGL renderer; web overlay processes included.</sub>

Video never touches the CPU: capture, compositing (Metal), preview and hardware encoding (VideoToolbox) share the same GPU buffers. When nothing on screen changes, nothing is redrawn. No Electron, no Chromium, no ffmpeg.

## Install

1. Download the latest `Midulive-…-macos-arm64.zip` from [Releases](https://github.com/midudev/midulive/releases/latest).
2. Unzip it and move **Midulive** to Applications.
3. Open it, add your stream keys in **Settings → Stream** (`⌘,`) and hold **Start Streaming**.

Requires macOS 14 or later on Apple Silicon.

## Build from source

```sh
git clone https://github.com/midudev/midulive && cd midulive
cargo run --release
```

Signing in to Twitch or YouTube needs your own app credentials in `.env.local`: see [Development](docs/DEVELOPMENT.md#platform-credentials).

### Linux (Wayland)

On Linux, `cargo run --locked` opens the shared Midulive desktop interface.
Add a screen or window source, then choose what to share in the desktop dialog.
Set up one RTMP/RTMPS destination under **Settings → Stream** and the recording
folder under **Settings → Recording**. The streaming and recording controls can
run together, using the same capture and H.264 encoder. Use `--simple-ui` to
open the previous Linux control window.

Install PipeWire, its PulseAudio
compatibility service, the desktop portal backend for your compositor, and
GStreamer development files. Screen capture requires a portal that supplies
linear AR24 or XR24 DMA-BUF frames, plus EGL and GStreamer's OpenGL elements
to import them.
The runtime also needs the PipeWire, PulseAudio, Good, Bad, Ugly and libav
GStreamer plugins.

Recording and streaming use H.264 hardware encoding via GStreamer's VA-API
plugin when the driver accepts the selected video settings, with x264 as a
fallback. Select the software H.264 encoder to force x264. Changes to capture
and encoder settings apply when starting a new capture session.

The command-line workflow is also available:

```bash
cargo build --locked
./target/debug/midulive --record grabacion.mp4

# Bash: enter the stream key without putting it in the command history.
read -rs -p 'Stream key: ' MIDULIVE_STREAM_KEY
MIDULIVE_STREAM_KEY="$MIDULIVE_STREAM_KEY" ./target/debug/midulive --stream rtmps://live.twitch.tv:443/app
unset MIDULIVE_STREAM_KEY
```

Confirm the source in the desktop dialog. Use the corresponding stop control
in the window or **Ctrl+C** in the terminal to finish the output. `--no-mic` disables the
microphone; system audio is controlled separately in Settings. An existing MP4
will not be overwritten. GStreamer debug logs can contain the stream key, so
avoid enabling or sharing them when publishing with real credentials.
The window also supports **Ctrl+Shift+R** for recording and **Ctrl+Shift+S** for streaming.

Linux supports one screen or window source and one streaming destination,
plus an MP4 recording. Scene composition, camera and browser sources,
simultaneous streaming destinations, OAuth, chat, and vertical video are
still macOS features.

Use `./target/debug/midulive --import-obs --dry-run [--obs-dir <path>]` for
a read-only OBS import preview; it does not inspect media files or detect devices.

#### TikTok LIVE on Linux (manual RTMP/RTMPS)

1. Open **Settings → Stream → TikTok** and click **Open TikTok LIVE Center** (`https://livecenter.tiktok.com/producer`).
2. Sign in to TikTok. If your account offers streaming with external software (RTMP), copy the **Server URL** and **Stream key** and paste them into Midulive.
3. Enable TikTok (you can optionally select the **Vertical** canvas if vertical output is enabled in **Settings → Video**) and start streaming.
4. While streaming, Midulive shows **Sending video** (`Enviando vídeo`): delivering RTMP packets does not guarantee the broadcast is public yet—if TikTok asks you to confirm going live on its web page, confirm it there.

> **Important:** Having permission to go LIVE from the TikTok mobile app does **not** guarantee RTMP / external software access. Midulive cannot infer account eligibility from empty URL/key fields, and this manual RTMP workflow requires no TikTok developer app, no backend, and no Linux system changes.

## Thanks

To [OBS Studio](https://obsproject.com) and everyone who has built it over the years. For more than a decade they have made live streaming free and open for everyone, and their work is the bar every streaming app is measured against. Midulive is an independent project that shares no code with OBS Studio, but it owes a lot to the path they opened. Thank you.

## License

Midulive is free software under the [GNU GPL v3](LICENSE), with two [additional terms](NOTICE.md):

- **Credit**: anything built from Midulive must say *"Based on Midulive by midudev"* in its About window.
- **Name and icon**: forks need their own name and icon. See [TRADEMARKS.md](TRADEMARKS.md).

Third-party notices are in [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md). Platform logos are trademarks of their owners.

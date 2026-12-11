//! Fuente de Navegador Web nativa para Linux (arquitectura desacoplada).
//!
//! Usa cualquier navegador basado en Chromium disponible en el sistema en modo
//! `--headless=new` con Chrome DevTools Protocol (CDP) sobre `127.0.0.1`:
//! - Fondo transparente real (`Emulation.setDefaultBackgroundColorOverride`).
//! - Inyección de CSS personalizado (`BrowserSource.css`).
//! - Streaming de fotogramas bajo demanda (`Page.startScreencast` en PNG).
//! - Sin `unsafe`, sin dependencias externas y listo para sustituirse por CEF
//!   embebido en empaquetados AppImage/Flatpak sin cambiar el compositor ni la UI.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::sources::SourceFrame;
use crate::config::BrowserSource;

const BROWSER_CANDIDATES: &[&str] = &[
    "chromium",
    "chromium-browser",
    "google-chrome-stable",
    "google-chrome",
    "brave",
    "brave-browser",
    "vivaldi",
    "microsoft-edge-stable",
    "microsoft-edge",
];

/// Busca un ejecutable Chromium compatible en `$JHONLIVE_BROWSER_BIN` o `$PATH`.
pub fn find_browser_binary() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("JHONLIVE_BROWSER_BIN") {
        let p = PathBuf::from(custom);
        if p.is_file() {
            return Some(p);
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in BROWSER_CANDIDATES {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Arranca un hilo productor que renderiza `spec` en BGRA y llama a `on_frame`.
pub fn spawn_browser(
    id: u64,
    spec: BrowserSource,
    stop: Arc<AtomicBool>,
    on_frame: impl Fn(Arc<SourceFrame>) + Send + 'static,
) -> Option<JoinHandle<()>> {
    std::thread::Builder::new()
        .name(format!("midulive-web-{id}"))
        .spawn(move || {
            if let Err(err) = run_browser(&spec, &stop, &on_frame) {
                log::warn!("Fuente Navegador {id}: {err:#}");
            }
        })
        .ok()
}

fn run_browser(
    spec: &BrowserSource,
    stop: &AtomicBool,
    on_frame: &impl Fn(Arc<SourceFrame>),
) -> Result<()> {
    let Some(url) = spec.resolved_url() else {
        return Ok(());
    };
    let bin = find_browser_binary()
        .context("no se encontró Chromium/Chrome/Brave en el sistema (instala chromium o define JHONLIVE_BROWSER_BIN)")?;
    let port = pick_free_port()?;
    let profile_dir = tempfile::Builder::new().prefix("midulive-web-").tempdir()?;
    let width = spec.width.clamp(64, 3840);
    let height = spec.height.clamp(64, 2160);

    let mut child = Command::new(&bin)
        .env("XDG_CONFIG_HOME", profile_dir.path())
        .env("XDG_CACHE_HOME", profile_dir.path())
        .args([
            "--headless=new",
            "--ozone-platform=headless",
            "--incognito",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-crash-reporter",
            "--disable-dev-shm-usage",
            "--disable-gpu-sandbox",
            "--disk-cache-size=1",
            "--media-cache-size=1",
            "--disable-background-timer-throttling",
            "--disable-backgrounding-occluded-windows",
            "--disable-renderer-backgrounding",
            "--autoplay-policy=no-user-gesture-required",
            "--hide-scrollbars",
            "--mute-audio",
            "--remote-debugging-address=127.0.0.1",
            &format!("--remote-debugging-port={port}"),
            &format!("--window-size={width},{height}"),
            &format!("--user-data-dir={}", profile_dir.path().display()),
            "about:blank",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("no se pudo lanzar {}", bin.display()))?;

    let result = drive_cdp(port, &url, width, height, &spec.css, stop, on_frame);
    terminate_child(&mut child);
    result
}

fn terminate_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn pick_free_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

fn wait_for_ws_path(port: u16, stop: &AtomicBool) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && !stop.load(Ordering::Relaxed) {
        if let Ok(body) = http_get_localhost(port, "/json/list")
            && let Ok(targets) = serde_json::from_str::<Vec<serde_json::Value>>(&body)
            && let Some(ws_url) = targets
                .iter()
                .find(|t| t["type"].as_str() == Some("page"))
                .and_then(|t| t["webSocketDebuggerUrl"].as_str())
        {
            if let Some(pos) = ws_url.find("/devtools/") {
                return Ok(ws_url[pos..].to_string());
            }
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    bail!("Chromium no expuso el puerto CDP 127.0.0.1:{port} a tiempo")
}

fn http_get_localhost(port: u16, path: &str) -> Result<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    write!(stream, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")?;
    stream.flush()?;
    read_http_body(&mut stream)
}

/// Lee una respuesta HTTP/1.1 respetando `Content-Length` sin esperar EOF,
/// porque el servidor DevTools de Chromium mantiene la conexión abierta (keep-alive)
/// incluso cuando se envía `Connection: close`.
fn read_http_body(reader: &mut impl Read) -> Result<String> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > 64 * 1024 {
            bail!("cabeceras HTTP demasiado grandes");
        }
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            bail!("conexión cerrada antes de completar cabeceras HTTP");
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let headers = std::str::from_utf8(&buf[..header_end]).context("cabeceras HTTP no UTF-8")?;
    let content_len = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim().eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().ok())?
        });

    let mut body = buf[header_end..].to_vec();
    if let Some(len) = content_len {
        if body.len() < len {
            let remaining = len - body.len();
            let start = body.len();
            body.resize(len, 0);
            reader.read_exact(&mut body[start..start + remaining])?;
        } else {
            body.truncate(len);
        }
    } else {
        reader.read_to_end(&mut body)?;
    }

    String::from_utf8(body).context("cuerpo HTTP no UTF-8")
}

fn drive_cdp(
    port: u16,
    url: &str,
    width: u32,
    height: u32,
    css: &str,
    stop: &AtomicBool,
    on_frame: &impl Fn(Arc<SourceFrame>),
) -> Result<()> {
    let ws_path = wait_for_ws_path(port, stop)?;
    if stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    log::info!("Fuente Navegador conectada a CDP 127.0.0.1:{port} ({url})");
    let mut ws = CdpSocket::connect(port, &ws_path)?;
    let mut next_id = 1u64;
    let mut send_cmd = |ws: &mut CdpSocket, method: &str, params: serde_json::Value| -> Result<()> {
        let id = next_id;
        next_id += 1;
        let payload = serde_json::json!({ "id": id, "method": method, "params": params }).to_string();
        ws.send_text(&payload)
    };

    send_cmd(&mut ws, "Page.enable", serde_json::json!({}))?;
    send_cmd(&mut ws, "Network.enable", serde_json::json!({}))?;
    send_cmd(&mut ws, "Network.setCacheDisabled", serde_json::json!({ "cacheDisabled": true }))?;
    send_cmd(
        &mut ws,
        "Emulation.setDeviceMetricsOverride",
        serde_json::json!({
            "width": width,
            "height": height,
            "deviceScaleFactor": 1,
            "mobile": false
        }),
    )?;
    send_cmd(
        &mut ws,
        "Emulation.setDefaultBackgroundColorOverride",
        serde_json::json!({ "color": { "r": 0, "g": 0, "b": 0, "a": 0 } }),
    )?;
    if !css.trim().is_empty() {
        let script = css_injection_script(css);
        send_cmd(&mut ws, "Page.addScriptToEvaluateOnNewDocument", serde_json::json!({ "source": script }))?;
    }
    send_cmd(
        &mut ws,
        "Page.startScreencast",
        serde_json::json!({
            "format": "png",
            "maxWidth": width,
            "maxHeight": height,
            "everyNthFrame": 2
        }),
    )?;
    send_cmd(&mut ws, "Page.navigate", serde_json::json!({ "url": url }))?;

    while !stop.load(Ordering::Relaxed) {
        let Some(text) = ws.read_text_timeout()? else { continue };
        let Ok(msg) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        if msg["method"].as_str() == Some("Page.screencastFrame") {
            if let Some(session_id) = msg["params"]["sessionId"].as_i64() {
                let _ = send_cmd(&mut ws, "Page.screencastFrameAck", serde_json::json!({ "sessionId": session_id }));
            }
            if let Some(b64) = msg["params"]["data"].as_str()
                && let Some(png_bytes) = decode_base64(b64)
                && let Ok(img) = image::load_from_memory_with_format(&png_bytes, image::ImageFormat::Png)
            {
                let rgba = img.to_rgba8();
                let (w, h) = rgba.dimensions();
                let mut bgra = rgba.into_raw();
                for px in bgra.chunks_exact_mut(4) {
                    px.swap(0, 2);
                }
                on_frame(Arc::new(SourceFrame { width: w, height: h, bgra }));
            }
        }
    }
    Ok(())
}

fn css_injection_script(css: &str) -> String {
    let escaped = serde_json::to_string(css).unwrap_or_else(|_| "\"\"".into());
    format!(
        "(() => {{ const apply = () => {{ const s = document.createElement('style'); s.textContent = {escaped}; (document.head || document.documentElement).appendChild(s); }}; if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', apply, {{ once: true }}); else apply(); }})();"
    )
}

/// Cliente WebSocket RFC 6455 minimalista para `127.0.0.1` (CDP local).
struct CdpSocket {
    reader: BufReader<TcpStream>,
    frame_buf: Vec<u8>,
}

impl CdpSocket {
    fn connect(port: u16, path: &str) -> Result<Self> {
        let mut stream = TcpStream::connect(("127.0.0.1", port))?;
        stream.set_read_timeout(Some(Duration::from_millis(100)))?;
        write!(
            stream,
            "GET {path} HTTP/1.1\r\n\
             Host: 127.0.0.1:{port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        )?;
        stream.flush()?;
        let mut reader = BufReader::new(stream);
        let mut status = String::new();
        reader.read_line(&mut status)?;
        if !status.contains("101") {
            bail!("handshake WebSocket rechazado: {}", status.trim());
        }
        loop {
            let mut line = String::new();
            reader.read_line(&mut line)?;
            if line == "\r\n" || line.is_empty() {
                break;
            }
        }
        Ok(Self { reader, frame_buf: Vec::new() })
    }

    fn send_text(&mut self, text: &str) -> Result<()> {
        let frame = encode_ws_text_frame(text.as_bytes());
        self.reader.get_mut().write_all(&frame)?;
        self.reader.get_mut().flush()?;
        Ok(())
    }

    fn read_text_timeout(&mut self) -> Result<Option<String>> {
        let mut message = Vec::new();
        let mut is_text = false;
        loop {
            let mut header = [0u8; 2];
            // Timeout corto solo al esperar el inicio de un mensaje nuevo.
            let wait = if message.is_empty() { Duration::from_millis(100) } else { Duration::from_secs(5) };
            let _ = self.reader.get_ref().set_read_timeout(Some(wait));
            match self.reader.read_exact(&mut header) {
                Ok(()) => {}
                Err(e)
                    if message.is_empty()
                        && matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) =>
                {
                    return Ok(None);
                }
                Err(e) => return Err(e.into()),
            }

            let _ = self.reader.get_ref().set_read_timeout(Some(Duration::from_secs(5)));
            let fin = (header[0] & 0x80) != 0;
            let opcode = header[0] & 0x0F;
            let masked = (header[1] & 0x80) != 0;
            let mut len = (header[1] & 0x7F) as u64;
            if len == 126 {
                let mut ext = [0u8; 2];
                self.reader.read_exact(&mut ext)?;
                len = u16::from_be_bytes(ext) as u64;
            } else if len == 127 {
                let mut ext = [0u8; 8];
                self.reader.read_exact(&mut ext)?;
                len = u64::from_be_bytes(ext);
            }
            let mask = if masked {
                let mut m = [0u8; 4];
                self.reader.read_exact(&mut m)?;
                Some(m)
            } else {
                None
            };
            let payload_len = len as usize;
            self.frame_buf.resize(payload_len, 0);
            self.reader.read_exact(&mut self.frame_buf)?;
            if let Some(m) = mask {
                for (i, b) in self.frame_buf.iter_mut().enumerate() {
                    *b ^= m[i & 3];
                }
            }

            match opcode {
                0x01 => {
                    is_text = true;
                    message.extend_from_slice(&self.frame_buf);
                    if fin {
                        let s = String::from_utf8(message)
                            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
                        return Ok(Some(s));
                    }
                }
                0x00 if is_text => {
                    message.extend_from_slice(&self.frame_buf);
                    if fin {
                        let s = String::from_utf8(message)
                            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
                        return Ok(Some(s));
                    }
                }
                0x08 => bail!("conexión CDP cerrada por Chromium"),
                0x09 => {
                    // Responder Pong a Ping de control sin interrumpir un mensaje fragmentado.
                    let pong = encode_ws_frame(0x8A, &self.frame_buf);
                    let _ = self.reader.get_mut().write_all(&pong);
                    let _ = self.reader.get_mut().flush();
                }
                _ => {
                    if message.is_empty() && fin {
                        return Ok(None);
                    }
                }
            }
        }
    }
}

fn encode_ws_text_frame(payload: &[u8]) -> Vec<u8> {
    encode_ws_frame(0x81, payload)
}

fn encode_ws_frame(first_byte: u8, payload: &[u8]) -> Vec<u8> {
    let mask = [0x12u8, 0x34, 0x56, 0x78];
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(first_byte);
    let len = payload.len();
    if len < 126 {
        out.push(0x80 | (len as u8));
    } else if len <= u16::MAX as usize {
        out.push(0x80 | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        out.push(b ^ mask[i & 3]);
    }
    out
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for &b in input.as_bytes() {
        if b == b'=' || b.is_ascii_whitespace() {
            continue;
        }
        buf = (buf << 6) | (val(b)? as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_base64_and_encodes_masked_ws_frame() {
        assert_eq!(decode_base64("SG9sYQ==").as_deref(), Some(b"Hola".as_slice()));
        let frame = encode_ws_text_frame(b"hi");
        assert_eq!(frame[0], 0x81);
        assert_eq!(frame[1], 0x80 | 2);
        assert_eq!(frame.len(), 2 + 4 + 2);
    }

    #[test]
    fn css_injection_escapes_quotes_safely() {
        let js = css_injection_script("body { background: \"transparent\"; }");
        assert!(js.contains("document.createElement('style')"));
        assert!(js.contains("\\\"transparent\\\""));
    }

    #[test]
    fn reads_keep_alive_http_body_by_content_length() {
        let payload = b"HTTP/1.1 200 OK\r\nContent-Length:13\r\nContent-Type:application/json\r\n\r\n[{\"ok\":true}]EXTRA_KEEPALIVE";
        let mut cursor = std::io::Cursor::new(&payload[..]);
        let body = read_http_body(&mut cursor).expect("parse body");
        assert_eq!(body, "[{\"ok\":true}]");
    }
}

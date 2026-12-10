//! Análisis de destinos RTMP/RTMPS para el motor y el importador de OBS.

use crate::i18n::tr;
use anyhow::{Context, Result, bail};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RtmpUrl {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    pub app: String,
    pub tc_url: String,
}

pub fn parse_url(server: &str) -> Result<RtmpUrl> {
    let server = server.trim();
    let (tls, rest) = if let Some(rest) = server.strip_prefix("rtmps://") {
        (true, rest)
    } else if let Some(rest) = server.strip_prefix("rtmp://") {
        (false, rest)
    } else {
        bail!("{}", tr("La URL debe empezar por rtmp:// o rtmps://", "The URL must start with rtmp:// or rtmps://"));
    };
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if authority.is_empty() {
        bail!("{}", tr("Falta el servidor en la URL", "The URL is missing the server"));
    }
    let default_port = if tls { 443 } else { 1935 };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            (host.to_string(), port.parse::<u16>().context(tr("Puerto inválido", "Invalid port"))?)
        }
        _ => (authority.to_string(), default_port),
    };
    let app = path.trim_matches('/').to_string();
    let scheme = if tls { "rtmps" } else { "rtmp" };
    let tc_url = format!("{scheme}://{host}:{port}/{app}");
    Ok(RtmpUrl { tls, host, port, app, tc_url })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_urls() {
        let url = parse_url("rtmps://a.rtmps.youtube.com:443/live2").unwrap();
        assert_eq!((url.tls, url.host.as_str(), url.port, url.app.as_str()), (true, "a.rtmps.youtube.com", 443, "live2"));

        let url = parse_url("rtmp://live.twitch.tv/app/").unwrap();
        assert_eq!((url.tls, url.port, url.app.as_str()), (false, 1935, "app"));
        assert_eq!(url.tc_url, "rtmp://live.twitch.tv:1935/app");

        let url = parse_url("rtmp://127.0.0.1:1936/live/extra").unwrap();
        assert_eq!(url.app, "live/extra");
        assert!(parse_url("http://example.com/x").is_err());
        assert!(parse_url("rtmp:///app").is_err());
    }
}

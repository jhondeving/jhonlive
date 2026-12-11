# Security Policy

JhonLive is a native Linux live streaming studio based on [Midulive](https://github.com/midudev/midulive) (GPL-3.0-only).

## Security guarantees

- `#![forbid(unsafe_code)]` is enforced across the application.
- Configuration and stream keys are stored locally in `~/.config/JhonLive/config.json` using atomic writes with strict `0600` file permissions.
- Stream keys are masked in the UI and sanitized from GStreamer error and warning logs.
- Embedded browser CDP endpoints bind strictly to `127.0.0.1`.

## Out of scope

- Local privilege escalation or access that already requires access to your Linux user account (where `~/.config/JhonLive/config.json` resides).
- Third-party streaming platforms (YouTube, Twitch, Kick, TikTok, Instagram, X, Facebook) — report platform issues directly to them.

## Reporting a vulnerability

If you discover a security issue in JhonLive, please report it privately to the repository maintainer before opening a public issue so it can be fixed and disclosed responsibly.

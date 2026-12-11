#!/usr/bin/env bash
# JhonLive — Instalador automatizado para Linux
# Uso: ./install.sh [--skip-deps] [--system] [--help]
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SKIP_DEPS=0
SYSTEM_INSTALL=0

usage() {
  cat <<'EOF'
JhonLive — Instalador para Linux

Uso:
  ./install.sh [opciones]

Opciones:
  --skip-deps   Omite la instalación de dependencias del sistema
  --system      Instala para todos los usuarios en /usr/local (requiere sudo)
  -h, --help    Muestra esta ayuda
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --skip-deps) SKIP_DEPS=1 ;;
    --system) SYSTEM_INSTALL=1 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Opción desconocida: $1" >&2; usage; exit 1 ;;
  esac
  shift
done

info()  { printf '\033[1;34m[JhonLive]\033[0m %s\n' "$*"; }
ok()    { printf '\033[1;32m[OK]\033[0m %s\n' "$*"; }
warn()  { printf '\033[1;33m[AVISO]\033[0m %s\n' "$*"; }
err()   { printf '\033[1;31m[ERROR]\033[0m %s\n' "$*" >&2; }

install_deps() {
  if [[ ! -r /etc/os-release ]]; then
    warn "No se encontró /etc/os-release; instala Rust, PipeWire y GStreamer manualmente."
    return 0
  fi
  # shellcheck disable=SC1091
  source /etc/os-release
  local distro="${ID:-} ${ID_LIKE:-}"

  info "Detectando distribución (${PRETTY_NAME:-Linux}) e instalando dependencias..."
  if [[ "$distro" =~ arch|cachyos|manjaro|endeavouros ]]; then
    sudo pacman -S --needed --noconfirm \
      rust cargo pkgconf clang cmake \
      pipewire xdg-desktop-portal \
      gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugins-ugly gst-libav gst-plugin-va
  elif [[ "$distro" =~ ubuntu|debian|pop|linuxmint ]]; then
    sudo apt-get update
    sudo apt-get install -y \
      build-essential pkg-config clang cmake libssl-dev \
      pipewire xdg-desktop-portal \
      libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
      gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
      gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly \
      gstreamer1.0-libav gstreamer1.0-vaapi
  elif [[ "$distro" =~ fedora|nobara|bazzite ]]; then
    sudo dnf install -y \
      rust cargo pkgconf-pkg-config clang cmake \
      pipewire xdg-desktop-portal \
      gstreamer1-devel gstreamer1-plugins-base-devel \
      gstreamer1-plugins-good gstreamer1-plugins-bad-free \
      gstreamer1-plugins-ugly gstreamer1-libav gstreamer1-vaapi
  elif [[ "$distro" =~ opensuse|suse ]]; then
    sudo zypper install -y \
      rust cargo pkg-config clang cmake \
      pipewire xdg-desktop-portal \
      gstreamer-devel gstreamer-plugins-base-devel \
      gstreamer-plugins-good gstreamer-plugins-bad \
      gstreamer-plugins-ugly gstreamer-plugins-libav
  else
    warn "Distribución no reconocida automáticamente (${ID:-desconocida})."
    warn "Asegúrate de tener instalados: Rust/Cargo, PipeWire, XDG Desktop Portal y GStreamer 1.22+ (base/good/bad/ugly/libav)."
  fi
}

if [[ "$SKIP_DEPS" -eq 0 ]]; then
  install_deps
else
  info "Omitiendo instalación de dependencias (--skip-deps)."
fi

if ! command -v cargo >/dev/null 2>&1; then
  err "No se encontró 'cargo'. Instala Rust (https://rustup.rs) o ejecuta ./install.sh sin --skip-deps."
  exit 1
fi

info "Compilando JhonLive en modo producción (--release)..."
cd "$ROOT_DIR"
cargo build --release

BIN_SRC="$ROOT_DIR/target/release/jhonlive"
ICON_SRC="$ROOT_DIR/resources/jhonlive.png"
DESKTOP_SRC="$ROOT_DIR/resources/io.jhonlive.JhonLive.desktop"

if [[ ! -x "$BIN_SRC" ]]; then
  err "No se encontró el binario compilado en $BIN_SRC"
  exit 1
fi

if [[ "$SYSTEM_INSTALL" -eq 1 ]]; then
  BIN_DIR="/usr/local/bin"
  ICON_DIR="/usr/local/share/icons/hicolor/256x256/apps"
  APP_DIR="/usr/local/share/applications"
  INSTALL_CMD=(sudo install)
else
  BIN_DIR="${XDG_BIN_HOME:-$HOME/.local/bin}"
  DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}"
  ICON_DIR="$DATA_DIR/icons/hicolor/256x256/apps"
  APP_DIR="$DATA_DIR/applications"
  INSTALL_CMD=(install)
fi

info "Instalando binario, icono y lanzador en $BIN_DIR..."
"${INSTALL_CMD[@]}" -Dm755 "$BIN_SRC" "$BIN_DIR/jhonlive"
"${INSTALL_CMD[@]}" -Dm644 "$ICON_SRC" "$ICON_DIR/io.jhonlive.JhonLive.png"

TMP_DESKTOP="$(mktemp)"
trap 'rm -f "$TMP_DESKTOP"' EXIT
sed "s|^Exec=.*|Exec=$BIN_DIR/jhonlive|" "$DESKTOP_SRC" > "$TMP_DESKTOP"
"${INSTALL_CMD[@]}" -Dm644 "$TMP_DESKTOP" "$APP_DIR/io.jhonlive.JhonLive.desktop"

if command -v update-desktop-database >/dev/null 2>&1; then
  if [[ "$SYSTEM_INSTALL" -eq 1 ]]; then
    sudo update-desktop-database "$APP_DIR" >/dev/null 2>&1 || true
  else
    update-desktop-database "$APP_DIR" >/dev/null 2>&1 || true
  fi
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  ICON_ROOT="$(dirname "$(dirname "$(dirname "$ICON_DIR")")")"
  if [[ "$SYSTEM_INSTALL" -eq 1 ]]; then
    sudo gtk-update-icon-cache -f -t "$ICON_ROOT" >/dev/null 2>&1 || true
  else
    gtk-update-icon-cache -f -t "$ICON_ROOT" >/dev/null 2>&1 || true
  fi
fi

ok "JhonLive instalado correctamente."
if [[ "$SYSTEM_INSTALL" -eq 0 && ":$PATH:" != *":$BIN_DIR:"* ]]; then
  warn "$BIN_DIR no está en tu PATH actual. Añade esta línea a tu ~/.bashrc o ~/.zshrc:"
  echo "  export PATH=\"$BIN_DIR:\$PATH\""
fi
echo "Ejecuta 'jhonlive' o ábrelo desde tu menú de aplicaciones."

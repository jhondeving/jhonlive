#!/usr/bin/env bash
# JhonLive — Desinstalador automatizado para Linux
# Uso: ./uninstall.sh [--system] [--purge] [--yes] [--help]
set -euo pipefail

SYSTEM_INSTALL=0
PURGE_CONFIG=0
ASSUME_YES=0

usage() {
  cat <<'EOF'
JhonLive — Desinstalador para Linux

Uso:
  ./uninstall.sh [opciones]

Opciones:
  --system      Desinstala la versión global de /usr/local (requiere sudo)
  --purge       Elimina también la configuración y escenas en ~/.config/JhonLive
  -y, --yes     No pedir confirmación al usar --purge
  -h, --help    Muestra esta ayuda
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --system) SYSTEM_INSTALL=1 ;;
    --purge) PURGE_CONFIG=1 ;;
    -y|--yes) ASSUME_YES=1 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Opción desconocida: $1" >&2; usage; exit 1 ;;
  esac
  shift
done

info() { printf '\033[1;34m[JhonLive]\033[0m %s\n' "$*"; }
ok()   { printf '\033[1;32m[OK]\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[AVISO]\033[0m %s\n' "$*"; }

if [[ "$SYSTEM_INSTALL" -eq 1 ]]; then
  BIN_PATH="/usr/local/bin/jhonlive"
  ICON_PATH="/usr/local/share/icons/hicolor/256x256/apps/io.jhonlive.JhonLive.png"
  DESKTOP_PATH="/usr/local/share/applications/io.jhonlive.JhonLive.desktop"
  APP_DIR="/usr/local/share/applications"
  RM_CMD=(sudo rm -f)
else
  BIN_DIR="${XDG_BIN_HOME:-$HOME/.local/bin}"
  DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}"
  BIN_PATH="$BIN_DIR/jhonlive"
  ICON_PATH="$DATA_DIR/icons/hicolor/256x256/apps/io.jhonlive.JhonLive.png"
  DESKTOP_PATH="$DATA_DIR/applications/io.jhonlive.JhonLive.desktop"
  APP_DIR="$DATA_DIR/applications"
  RM_CMD=(rm -f)
fi

info "Eliminando binario, icono y lanzador de JhonLive..."
"${RM_CMD[@]}" "$BIN_PATH" "$ICON_PATH" "$DESKTOP_PATH"

if command -v update-desktop-database >/dev/null 2>&1 && [[ -d "$APP_DIR" ]]; then
  if [[ "$SYSTEM_INSTALL" -eq 1 ]]; then
    sudo update-desktop-database "$APP_DIR" >/dev/null 2>&1 || true
  else
    update-desktop-database "$APP_DIR" >/dev/null 2>&1 || true
  fi
fi

CONFIG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/JhonLive"
if [[ "$PURGE_CONFIG" -eq 1 ]]; then
  if [[ -d "$CONFIG_DIR" ]]; then
    if [[ "$ASSUME_YES" -eq 0 ]]; then
      read -r -p "¿Seguro que quieres borrar tus escenas y ajustes en $CONFIG_DIR? [s/N] " reply
      if [[ ! "$reply" =~ ^[sSyY]$ ]]; then
        warn "Configuración conservada en $CONFIG_DIR."
        ok "JhonLive desinstalado."
        exit 0
      fi
    fi
    rm -rf "$CONFIG_DIR"
    info "Configuración eliminada ($CONFIG_DIR)."
  fi
else
  if [[ -d "$CONFIG_DIR" ]]; then
    info "Tu configuración y escenas se conservaron en $CONFIG_DIR (usa --purge para borrarlas)."
  fi
fi

ok "JhonLive desinstalado correctamente."

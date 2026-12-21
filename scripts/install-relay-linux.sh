#!/usr/bin/env bash
# ParsRust Relay-Server Installer fuer Linux (Debian/Ubuntu/Fedora/Arch etc.)
# Baut `parsrust` aus dem Repo und richtet optional einen systemd-Dienst ein.
#
# Nutzung:
#   curl -fsSL https://raw.githubusercontent.com/Malionaro/parsrust/main/scripts/install-relay-linux.sh | sudo bash
#   oder lokal:
#   sudo bash scripts/install-relay-linux.sh [--port 47998] [--repo-url URL] [--no-service]
set -euo pipefail

PORT="47998"
REPO_URL="https://github.com/Malionaro/parsrust.git"
INSTALL_DIR="/opt/parsrust"
BIN_PATH="/usr/local/bin/parsrust"
SERVICE_NAME="parsrust-relay"
INSTALL_SERVICE=1

while [[ $# -gt 0 ]]; do
  case "$1" in
    --port) PORT="$2"; shift 2 ;;
    --repo-url) REPO_URL="$2"; shift 2 ;;
    --no-service) INSTALL_SERVICE=0; shift ;;
    -h|--help)
      echo "Nutzung: sudo bash scripts/install-relay-linux.sh [--port 47998] [--repo-url URL] [--no-service]"
      exit 0
      ;;
    *) echo "Unbekanntes Argument: $1" >&2; exit 1 ;;
  esac
done

if [[ "${EUID}" -ne 0 ]]; then
  echo "Fehler: Bitte als root oder mit sudo ausfuehren." >&2
  exit 1
fi

echo "[1/4] Systemabhaengigkeiten pruefen..."
if command -v apt-get >/dev/null 2>&1; then
  apt-get update -y
  apt-get install -y --no-install-recommends git curl build-essential pkg-config libssl-dev ca-certificates
elif command -v dnf >/dev/null 2>&1; then
  dnf install -y git curl gcc gcc-c++ make pkgconfig openssl-devel ca-certificates
elif command -v pacman >/dev/null 2>&1; then
  pacman -Sy --noconfirm git curl base-devel pkgconf openssl ca-certificates
else
  echo "Hinweis: Paketmanager nicht erkannt — stelle sicher, dass git, curl, gcc, pkg-config und openssl-dev installiert sind."
fi

echo "[2/4] Rust (cargo/rustc) pruefen..."
if ! command -v cargo >/dev/null 2>&1; then
  if [[ -x /root/.cargo/bin/cargo ]]; then
    export PATH="/root/.cargo/bin:${PATH}"
  else
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
    export PATH="${HOME}/.cargo/bin:${PATH}"
  fi
fi

echo "[3/4] ParsRust holen und Release-Binary bauen..."
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd || true)"
if [[ -f "${SCRIPT_DIR}/../Cargo.toml" ]]; then
  SRC_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
else
  if [[ -d "${INSTALL_DIR}/.git" ]]; then
    git -C "${INSTALL_DIR}" fetch --depth 1 origin main
    git -C "${INSTALL_DIR}" reset --hard origin/main
  else
    rm -rf "${INSTALL_DIR}"
    git clone --depth 1 "${REPO_URL}" "${INSTALL_DIR}"
  fi
  SRC_DIR="${INSTALL_DIR}"
fi

(cd "${SRC_DIR}" && cargo build --release --locked 2>/dev/null || cargo build --release)
install -m 0755 "${SRC_DIR}/target/release/parsrust" "${BIN_PATH}"
echo "Binary installiert: ${BIN_PATH}"

if [[ "${INSTALL_SERVICE}" -eq 1 ]] && command -v systemctl >/dev/null 2>&1; then
  echo "[4/4] systemd-Dienst '${SERVICE_NAME}' einrichten (Port ${PORT} TCP+UDP)..."
  cat >/etc/systemd/system/${SERVICE_NAME}.service <<EOF
[Unit]
Description=ParsRust Relay Server (TCP signaling + UDP forwarding)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=${BIN_PATH} relay --listen 0.0.0.0:${PORT}
Restart=always
RestartSec=3
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=true
PrivateTmp=true

[Install]
WantedBy=multi-user.target
EOF
  systemctl daemon-reload
  systemctl enable --now "${SERVICE_NAME}"
  echo "OK: Dienst '${SERVICE_NAME}' laeuft auf 0.0.0.0:${PORT} (TCP + UDP)."
  echo "Status : systemctl status ${SERVICE_NAME}"
  echo "Logs   : journalctl -u ${SERVICE_NAME} -f"
else
  echo "[4/4] systemd uebersprungen. Manueller Start:"
  echo "  ${BIN_PATH} relay --listen 0.0.0.0:${PORT}"
fi

echo ""
echo "Firewall-Hinweis: TCP und UDP Port ${PORT} oeffnen (z. B. 'ufw allow ${PORT}/tcp && ufw allow ${PORT}/udp')."

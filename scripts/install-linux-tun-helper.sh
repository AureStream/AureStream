#!/usr/bin/env bash
# Install AureStream Linux TUN helper for local development
# (systemd socket + rust helper + trusted sing-box binary).
set -euo pipefail

ROOT="${AURESTREAM_ROOT:-$(cd "$(dirname "$0")/.." && pwd)}"
HELPER_SRC="$ROOT/crates/aurestream-platform-tun/linux-helper"
HELPER_DST_DIR="/usr/lib/AureStream"
HELPER_DST="$HELPER_DST_DIR/aurestream-tun-helper"
KERNELS_DST="$HELPER_DST_DIR/kernels"
SINGBOX_DST="$KERNELS_DST/sing-box"
ASSET_SRC="$ROOT/src-tauri/resources"
ASSET_DST="$HELPER_DST_DIR/resources"
SOCKET_DST="/etc/systemd/system/aurestream-tun.socket"
SERVICE_DST="/etc/systemd/system/aurestream-tun.service"
POLICY_DST="/usr/share/polkit-1/actions/com.root.aurestream.policy"
RULE_DST="/etc/polkit-1/rules.d/49-aurestream.rules"

echo "Building aurestream-tun-helper..."
cargo build -p aurestream-platform-tun --bin aurestream-tun-helper --release --manifest-path "$ROOT/Cargo.toml"
HELPER_BIN="$ROOT/target/release/aurestream-tun-helper"
if [[ ! -f "$HELPER_BIN" ]]; then
  echo "missing $HELPER_BIN after cargo build" >&2
  exit 1
fi

SINGBOX_SRC="${AURESTREAM_SINGBOX_PATH:-$ASSET_SRC/kernels/sing-box}"
if [[ ! -f "$SINGBOX_SRC" ]]; then
  echo "missing sing-box binary ($SINGBOX_SRC); run pnpm download-kernels or set AURESTREAM_SINGBOX_PATH" >&2
  exit 1
fi

run_as_root() {
  if [[ "$(id -u)" -eq 0 ]]; then
    "$@"
  elif command -v pkexec >/dev/null 2>&1; then
    pkexec "$@"
  else
    sudo "$@"
  fi
}

echo "Installing AureStream TUN helper -> $HELPER_DST"
run_as_root bash -c '
set -euo pipefail
install -d -m 755 "$1" "$2" "$3"
install -o root -g root -m 755 "$4" "$5"
install -o root -g root -m 755 "$6" "$7"
install -d -m 755 "$(dirname "$8")"
install -m 644 "$9" "$8"
install -m 644 "${11}" "${10}"
install -d -m 755 "$(dirname "${12}")"
install -m 644 "${13}" "${12}"
install -d -m 755 "$(dirname "${14}")"
install -m 644 "${15}" "${14}"
for srs in geosite-cn.srs geoip-cn.srs; do
  if [[ -f "${16}/$srs" ]]; then
    install -o root -g root -m 644 "${16}/$srs" "$3/$srs"
  fi
done
systemctl stop aurestream-tun.service 2>/dev/null || true
systemctl stop aurestream-tun.socket 2>/dev/null || true
rm -rf /run/aurestream-tun
install -d -m 755 /run/aurestream-tun
if command -v systemctl >/dev/null 2>&1; then
  systemctl daemon-reload
  systemctl enable --now aurestream-tun.socket
  systemctl restart aurestream-tun.socket || true
fi
"$5" install-units 2>/dev/null || true
' _ \
  "$HELPER_DST_DIR" "$KERNELS_DST" "$ASSET_DST" \
  "$HELPER_BIN" "$HELPER_DST" \
  "$SINGBOX_SRC" "$SINGBOX_DST" \
  "$SOCKET_DST" "$HELPER_SRC/aurestream-tun.socket" \
  "$SERVICE_DST" "$HELPER_SRC/aurestream-tun.service" \
  "$POLICY_DST" "$HELPER_SRC/com.root.aurestream.policy" \
  "$RULE_DST" "$HELPER_SRC/49-aurestream.rules" \
  "$ASSET_SRC"

echo "OK: helper installed."
echo "  helper  : $HELPER_DST"
echo "  sing-box: $SINGBOX_DST"
echo "  socket  : $SOCKET_DST"

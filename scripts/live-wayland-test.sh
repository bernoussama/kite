#!/usr/bin/env bash
# Run the live Wayland test in a throwaway headless compositor. It gets its own runtime
# directory, D-Bus and config, so it cannot reach the desktop it is started from.
# Needs labwc, wlr-randr, grim, wtype, dbus-run-session and Python with GTK 3.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo test -q -p kite-platform --test live_wayland --no-run
scratch=$(mktemp -d)
mkdir -m 700 "$scratch/run" "$scratch/config"
cat > "$scratch/inside.sh" <<'EOF'
wlr-randr --output HEADLESS-1 --custom-mode 1280x720 --pos 0,0 \
          --output HEADLESS-2 --custom-mode 1280x720 --pos -1280,-210
# Every real seat has a keyboard. Without one, clients see it appear and vanish with
# each virtual keyboard and miss keys in between.
wtype -s 40000 -k F20 &
cargo test -q -p kite-platform --test live_wayland -- --ignored --nocapture 2>&1
echo $? > "$1/status"
kill %1
EOF

# dbus-broker, the usual accessibility bus, cannot run without systemd.
env -u HYPRLAND_INSTANCE_SIGNATURE -u WAYLAND_DISPLAY -u DISPLAY -u DBUS_SESSION_BUS_ADDRESS \
  -u AT_SPI_BUS_ADDRESS XDG_RUNTIME_DIR="$scratch/run" XDG_CONFIG_HOME="$scratch/config" \
  WLR_BACKENDS=headless WLR_HEADLESS_OUTPUTS=2 WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 \
  GDK_BACKEND=wayland NO_AT_BRIDGE=0 ATSPI_DBUS_IMPLEMENTATION=dbus-daemon \
  timeout 45 dbus-run-session -- labwc -S "bash $scratch/inside.sh $scratch" \
  2> "$scratch/labwc.log" || { tail -20 "$scratch/labwc.log"; }
[[ $(cat "$scratch/status" 2>/dev/null) == 0 ]] || { echo "failed; logs in $scratch"; exit 1; }

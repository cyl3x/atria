# niri-stack.sh CONFIG: written by headless start --niri
set -u
WLR_BACKENDS=headless WLR_RENDERER=gles2 WLR_RENDER_DRM_DEVICE=$NODE WLR_HEADLESS_OUTPUTS=1 \
  WAYLAND_DISPLAY= "$LABWC_BIN" >"$LOGDIR/labwc.log" 2>&1 &
labwc=$!
for _ in $(seq 50); do [ -S "$XDG_RUNTIME_DIR/wayland-0" ] && break; sleep 0.1; done
[ -S "$XDG_RUNTIME_DIR/wayland-0" ] || { echo "stack: labwc gave no socket"; kill $labwc; exit 1; }
# no --session: it would remove WAYLAND_DISPLAY, and niri would pick its TTY backend
WAYLAND_DISPLAY=wayland-0 "$NIRI_BIN" --config "$1" >"$LOGDIR/niri.log" 2>&1 &
niri=$!
for _ in $(seq 100); do ls "$XDG_RUNTIME_DIR"/niri.wayland-*.sock >/dev/null 2>&1 && break; sleep 0.1; done
socket=$(ls "$XDG_RUNTIME_DIR"/niri.wayland-*.sock 2>/dev/null | head -1)
[ -n "$socket" ] || { echo "stack: niri gave no socket"; kill $niri $labwc; exit 1; }
echo "$socket" >"$SESSION/niri.sock"
echo "stack: niri up ($socket)"
wait $niri
echo "stack: niri exited $?"
kill $labwc 2>/dev/null

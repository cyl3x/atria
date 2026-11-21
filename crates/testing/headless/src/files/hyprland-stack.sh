# hyprland-stack.sh CONFIG: written by headless start --hyprland
set -u
WLR_BACKENDS=headless WLR_RENDERER=gles2 WLR_RENDER_DRM_DEVICE=$NODE WLR_HEADLESS_OUTPUTS=1 \
  WAYLAND_DISPLAY= "$LABWC_BIN" >"$LOGDIR/labwc.log" 2>&1 &
labwc=$!
for _ in $(seq 50); do [ -S "$XDG_RUNTIME_DIR/wayland-0" ] && break; sleep 0.1; done
[ -S "$XDG_RUNTIME_DIR/wayland-0" ] || { echo "stack: labwc gave no socket"; kill $labwc; exit 1; }
WAYLAND_DISPLAY=wayland-0 "$HYPRLAND_BIN" --config "$1" >"$LOGDIR/hyprland.log" 2>&1 &
hyprland=$!
for _ in $(seq 100); do ls "$XDG_RUNTIME_DIR"/hypr/*/.socket.sock >/dev/null 2>&1 && break; sleep 0.1; done
signature=$(basename "$(dirname "$(ls "$XDG_RUNTIME_DIR"/hypr/*/.socket.sock 2>/dev/null | head -1)")")
[ -n "$signature" ] && [ "$signature" != . ] || { echo "stack: Hyprland gave no socket"; kill $hyprland $labwc; exit 1; }
echo "$signature" >"$SESSION/hypr.sig"
echo "stack: Hyprland up ($signature)"
wait $hyprland
echo "stack: Hyprland exited $?"
kill $labwc 2>/dev/null

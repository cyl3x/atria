# sandbox.sh DIR CMD...: written by headless start --hyprland and --niri
set -eu
dir=$1; shift
rt=$RUNTIME
node=$NODE
mkdir -p "$dir/home" "$dir/keep"
chmod 700 "$rt"
nodes="null zero full random urandom"
for n in $nodes; do touch "$dir/keep/$n"; mount --bind "/dev/$n" "$dir/keep/$n"; done
touch "$dir/keep/render"; mount --bind "$node" "$dir/keep/render"
mount -t tmpfs -o mode=755 tmpfs /dev
for n in $nodes; do touch "/dev/$n"; mount --bind "$dir/keep/$n" "/dev/$n"; done
mkdir /dev/dri /dev/shm; touch "$node"; mount --bind "$dir/keep/render" "$node"
mount -t tmpfs -o mode=1777 tmpfs /dev/shm
mkdir /dev/pts; mount -t devpts -o newinstance,ptmxmode=0666,mode=620 devpts /dev/pts; ln -s pts/ptmx /dev/ptmx
ln -s /proc/self/fd /dev/fd; ln -s /proc/self/fd/0 /dev/stdin; ln -s /proc/self/fd/1 /dev/stdout; ln -s /proc/self/fd/2 /dev/stderr
mount -t tmpfs tmpfs /run/udev
mount -t tmpfs tmpfs /run/dbus
# refuse to go on unless the seat is out of reach
[ "$(ls /dev/dri)" = "$(basename "$node")" ] || { echo "sandbox: /dev/dri has $(ls /dev/dri)"; exit 1; }
[ ! -e /dev/input ] && [ ! -e /dev/tty0 ] && [ ! -e /dev/tty1 ] || { echo "sandbox: input or tty visible"; exit 1; }
[ ! -e /run/dbus/system_bus_socket ] && [ ! -e /run/seatd.sock ] || { echo "sandbox: a seat service visible"; exit 1; }
[ -z "$(ls /run/udev)" ] || { echo "sandbox: udev visible"; exit 1; }
export HOME="$dir/home" XDG_CONFIG_HOME="$dir/home/.config" XDG_CACHE_HOME="$dir/home/.cache" \
  XDG_DATA_HOME="$dir/home/.local/share" XDG_STATE_HOME="$dir/home/.local/state" XDG_RUNTIME_DIR="$rt" \
  LIBSEAT_BACKEND=none
unset DBUS_SESSION_BUS_ADDRESS DBUS_SYSTEM_BUS_ADDRESS
echo "sandbox: ok ($(ls /dev | tr '\n' ' '))"
exec unshare --user --map-user="$OUTER_UID" --map-group="$OUTER_GID" -- sh -c '
  if ( exec 3<>"$NODE" ); then echo "sandbox: render node opens"; else echo "sandbox: render node does not open"; fi
  exec "$@"' sandbox "$@"

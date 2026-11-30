#!/usr/bin/env bash
# The release tarball, in the /usr/local layout of docs/guide/install-other-distributions.md. It is
# built in Ubuntu 26.04, the oldest distribution that page supports, so its glibc is one every
# supported distribution has; then it is unpacked in Arch Linux and Ubuntu with only the runtime packages,
# and every example is checked. Builds HEAD's committed tree. Needs docker and a network.
#
#   tools/release.sh <version> <out-dir>    writes atria-<version>-<arch>-linux.tar.gz and its .sha256
set -euo pipefail

[ $# -eq 2 ] || { echo "usage: $0 <version> <out-dir>" >&2; exit 2; }
version=$1
root=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$2"
out=$(cd "$2" && pwd)
name=atria-$version-$(uname -m)-linux

[ "$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -n 1)" = "$version" ] ||
  { echo "the workspace's version in Cargo.toml is not $version" >&2; exit 1; }

docker run --rm -v "$root:/src:ro" -v "$out:/out" -e NAME="$name" -e OWNER="$(id -u):$(id -g)" \
  -e CARGO_BUILD_JOBS ubuntu:26.04 bash -euo pipefail -c '
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -q
    apt-get install -qy --no-install-recommends build-essential git curl ca-certificates patch \
      pkg-config libclang-dev libwayland-dev libxkbcommon-dev libegl-dev libfontconfig-dev \
      libpipewire-0.3-dev libpam0g-dev rustup
    git -c safe.directory="*" clone -q /src /build
    cd /build
    tools/vendor.sh refresh
    cargo build --release --locked -p atria
    s=/stage/$NAME
    install -Dm755 -t "$s/bin" target/release/atria target/release/atria-lock-auth target/release/pinentry-atria
    # as the Nix package: the symbols stay for a backtrace, the line tables go (atria: 276 MB to 67)
    strip --strip-debug "$s"/bin/*
    mkdir -p "$s/share/atria" "$s/share/doc/atria"
    cp -R examples contrib "$s/share/atria/"
    # the pictures of the READMEs
    rm -r "$s"/share/atria/examples/{cytria,gnotria,noctria}/media
    cp LICENSE README.md "$s/share/doc/atria/"
    sed "s|/usr/bin/|/usr/local/bin/|" contrib/systemd/atria.service |
      install -Dm644 /dev/stdin "$s/lib/systemd/user/atria.service"
    tar -C /stage --owner=0 --group=0 -czf "/out/$NAME.tar.gz" "$NAME"
    chown "$OWNER" "/out/$NAME.tar.gz"
  '

# unpacked where only the runtime packages of the install page are: <image> <their install command>
smoke() {
  docker run --rm -v "$out:/out:ro" -e NAME="$name" "$1" bash -euo pipefail -c "$2"'
    tar -C /usr/local --strip-components=1 -xf "/out/$NAME.tar.gz"
    if ldd /usr/local/bin/atria /usr/local/bin/atria-lock-auth /usr/local/bin/pinentry-atria | grep "not found"; then exit 1; fi
    atria --version
    for example in cytria gnotria noctria greeter; do
      atria check --config "/usr/local/share/atria/examples/$example"
    done
  '
}
smoke archlinux:latest 'pacman -Syu --noconfirm --needed wayland libxkbcommon libglvnd fontconfig libpipewire pam sway \
  pipewire wireplumber pipewire-pulse ttf-dejavu tzdata xkeyboard-config mesa adwaita-icon-theme > /dev/null;'
smoke ubuntu:26.04 'apt-get update -q && DEBIAN_FRONTEND=noninteractive apt-get install -qy --no-install-recommends sway \
  pipewire wireplumber pipewire-pulse fonts-dejavu-core tzdata xkb-data libwayland-egl1 libgl1-mesa-dri adwaita-icon-theme > /dev/null;'

(cd "$out" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")

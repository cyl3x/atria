#!/usr/bin/env bash
# Maintains the vendored crates as a patch series per crate (docs/decisions/0005-vendored-patch-series.md).
# vendor/<crate>/ is generated, not committed: from the .crate that vendor/crates.toml pins, plus the series.
#
#   refresh [<crate>]              generate vendor/<crate> (every crate without one) when its stamp is stale
#   refresh --from <dir> --out <dir>   offline: .crate files from <dir>, the crates into <out>/<crate> (Nix)
#   edit <crate> [--fresh]         a scratch repo: the registry source, then the series as commits; prints its path
#                                  (an existing one is kept with its work; --fresh recreates it)
#   export <crate> <repo>          write the repo's commits back as the series, then refresh
#   upgrade <crate> <version>      rebase the series onto a new release; on success pin it, export and refresh
#   drop <crate> <slug>            remove one patch (a release made it unneeded), then refresh
#   try <crate> <version>          rebase the series onto a release in a scratch repo; changes nothing
#   probe                          try the newest release in each crate's major line; exits 1 on a conflict
#   verify                         vendor/crates.toml's checksums are the ones crates.io publishes
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cache=${XDG_CACHE_HOME:-$HOME/.cache}/atria-vendor
pins=$root/vendor/crates.toml
# where the generated crates go, and where offline .crate files are (refresh --from --out)
out_dir=$root/vendor
crate_dir=
# set by rebase_series
conflict_patch=
conflict_files=
emptied=
crates=(femtovg i-slint-renderer-femtovg i-slint-core i-slint-compiler i-slint-renderer-software nonstick slint-interpreter)

# a scratch repo must never reach the user's git configuration: signing would open a prompt on the desktop
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null

die() { echo "tools/vendor.sh: $*" >&2; exit 1; }

check_crate() {
  local c
  for c in "${crates[@]}"; do [ "$c" = "$1" ] && return 0; done
  die "unknown crate $1 (one of: ${crates[*]})"
}

# a field of a crate's entry in vendor/crates.toml
pin() {
  awk -v crate="[$1]" -v key="$2" '
    $0 == crate { inside = 1; next }
    /^\[/ { inside = 0 }
    inside && $1 == key { gsub(/"/, "", $3); print $3 }' "$pins"
}

vendored_version() { pin "$1" version; }

# rewrites a crate's entry in vendor/crates.toml
pin_set() {
  awk -v crate="[$1]" -v version="$2" -v sha="$3" '
    $0 == crate { inside = 1 }
    /^\[/ && $0 != crate { inside = 0 }
    inside && $1 == "version" { print "version = \"" version "\""; next }
    inside && $1 == "sha256" { print "sha256 = \"" sha "\""; next }
    { print }' "$pins" > "$pins.new"
  mv "$pins.new" "$pins"
}

index_path() {
  local n=$1
  case ${#n} in
    1) echo "1/$n" ;;
    2) echo "2/$n" ;;
    3) echo "3/${n:0:1}/$n" ;;
    *) echo "${n:0:2}/${n:2:2}/$n" ;;
  esac
}

# the checksum crates.io publishes for a release
index_checksum() {
  curl -fsSL "https://index.crates.io/$(index_path "$1")" |
    sed -n "s/.*\"cksum\":\"\([0-9a-f]*\)\".*\"vers\":\"$2\".*/\1/p;s/.*\"vers\":\"$2\".*\"cksum\":\"\([0-9a-f]*\)\".*/\1/p" | head -n1
}

# the path of a verified .crate: from the offline directory, or downloaded once into the cache
fetch_crate() {
  local name=$1 version=$2 file expected
  if [ "$version" = "$(vendored_version "$name")" ]; then
    expected=$(pin "$name" sha256)
  else
    expected=$(index_checksum "$name" "$version")
    [ -n "$expected" ] || die "$name $version is not on crates.io"
  fi
  if [ -n "$crate_dir" ]; then
    file="$crate_dir/$name-$version.crate"
    [ -s "$file" ] || die "$file is missing"
  else
    file="$cache/crates/$name-$version.crate"
    if [ ! -s "$file" ]; then
      mkdir -p "$cache/crates"
      curl -fsSL "https://static.crates.io/crates/$name/$name-$version.crate" -o "$file.part" ||
        die "cannot download $name $version from crates.io (it needs curl and a network)"
      mv "$file.part" "$file"
    fi
  fi
  [ "$(sha256sum "$file" | cut -d' ' -f1)" = "$expected" ] ||
    die "$file does not match the sha256 of $name $version ($expected); delete it, or fix vendor/crates.toml"
  echo "$file"
}

# what a generated crate was made from, byte for byte; build.rs of atria-core compares it
inputs_text() {
  local name=$1 file
  printf 'version %s\nsha256 %s\n' "$(pin "$name" version)" "$(pin "$name" sha256)"
  series_files "$name" | while read -r file; do
    printf 'patch %s\n' "$(basename "$file")"
    cat "$file"
  done
}

# the registry source of a crate, stripped the way vendoring does: tests, examples, benches, repository files,
# the module declaration of tests, and the manifest's test, example and dev-dependency tables
registry_source() {
  local name=$1 version=$2 dest=$3 crate_file unpacked
  crate_file=$(fetch_crate "$name" "$version")
  unpacked=$(mktemp -d)
  tar -xzf "$crate_file" -C "$unpacked"
  mkdir -p "$dest"
  cp -a "$unpacked/$name-$version/." "$dest/"
  rm -rf "$unpacked"
  (
    cd "$dest"
    rm -rf tests examples benches book .github
    rm -f .gitignore rustfmt.toml Cargo.toml.orig Cargo.lock .cargo_vcs_info.json .cargo-ok
    find . -name tests.rs -delete
    local lib
    for lib in lib.rs src/lib.rs; do
      if [ -f "$lib" ]; then sed -i '/^#\[cfg(test)\]$/{N;/\nmod tests;$/d}' "$lib"; fi
    done
    awk 'BEGIN { RS = ""; first = 1 }
      { split($0, lines, "\n") }
      lines[1] ~ /^\[\[(test|example|bench)\]\]/ { next }
      lines[1] ~ /^\[(target\..*\.)?dev-dependencies(\.|\])/ { next }
      { printf "%s%s", (first ? "" : "\n\n"), $0; first = 0 }
      END { print "" }' Cargo.toml > Cargo.toml.new
    mv Cargo.toml.new Cargo.toml
  )
}

# an empty repo with a neutral identity, whose rerere cache outlives it
new_repo() {
  local repo=$1 name=$2
  rm -rf "$repo"
  mkdir -p "$repo" "$cache/rr-cache/$name"
  git -C "$repo" init -q
  git -C "$repo" config user.name atria
  git -C "$repo" config user.email noreply@atria.invalid
  git -C "$repo" config commit.gpgsign false
  git -C "$repo" config tag.gpgsign false
  git -C "$repo" config core.hooksPath /dev/null
  git -C "$repo" config rerere.enabled true
  git -C "$repo" config gc.auto 0
  ln -s "$cache/rr-cache/$name" "$repo/.git/rr-cache"
}

# the registry source as a commit, which the atria-base tag marks: the series is what lies above it, and its
# subject ("<crate> <version>") says which release the repo is based on
commit_base() {
  local repo=$1 name=$2 version=$3
  registry_source "$name" "$version" "$repo"
  git -C "$repo" add -A -f
  git -C "$repo" commit -q -m "$name $version"
  git -C "$repo" tag -f atria-base >/dev/null
}

series_files() {
  local dir="$root/vendor/patches/$1"
  if [ -d "$dir" ]; then find "$dir" -maxdepth 1 -name '*.patch' | LC_ALL=C sort; fi
  return 0
}

apply_series() {
  local repo=$1 name=$2 files
  mapfile -t files < <(series_files "$name")
  [ "${#files[@]}" -gt 0 ] || return 0
  git -C "$repo" am -q --no-gpg-sign "${files[@]}" || {
    git -C "$repo" am --abort || true
    die "vendor/patches/$name does not apply to $name's registry source at the base the repo has"
  }
}

# generates <out>/<crate> from the pinned registry source plus the series, unless it is fresh
build_vendor() {
  local name=$1 version tmp
  version=$(vendored_version "$name")
  [ -n "$version" ] || die "$name has no entry in vendor/crates.toml"
  if [ -f "$out_dir/$name/.atria-inputs" ] && [ "$(inputs_text "$name")" = "$(cat "$out_dir/$name/.atria-inputs")" ]; then
    return 0
  fi
  tmp=$(mktemp -d)
  new_repo "$tmp/r" "$name"
  commit_base "$tmp/r" "$name" "$version"
  apply_series "$tmp/r" "$name"
  rm -rf "$tmp/r/.git" "${out_dir:?}/$name"
  inputs_text "$name" > "$tmp/r/.atria-inputs"
  mkdir -p "$out_dir"
  mv "$tmp/r" "$out_dir/$name"
  rm -rf "$tmp"
  echo "generated vendor/$name ($name $version)" >&2
}

cmd_refresh() {
  local name
  if [ "${1:-}" = --from ]; then
    [ "${3:-}" = --out ] && [ $# -eq 4 ] || usage
    crate_dir=$(cd "$2" && pwd)
    mkdir -p "$4"
    out_dir=$(cd "$4" && pwd)
    # nothing may outlive the sandbox: the rerere cache goes with the scratch repos
    cache=$(mktemp -d)
    set -- "${crates[@]}"
  elif [ $# -eq 0 ]; then
    set -- "${crates[@]}"
  fi
  for name in "$@"; do
    check_crate "$name"
    build_vendor "$name"
  done
}

write_series() {
  local name=$1 repo=$2 out f
  git -C "$repo" rev-parse -q --verify atria-base >/dev/null || die "$repo has no atria-base tag: it is not a repo made by edit or upgrade"
  out=$(mktemp -d)
  git -C "$repo" format-patch -q -N --zero-commit --no-signature --filename-max-length=80 -o "$out" atria-base..HEAD
  rm -rf "${root:?}/vendor/patches/$name"
  mkdir -p "$root/vendor/patches/$name"
  for f in "$out"/*.patch; do
    [ -e "$f" ] || continue
    # the commit date is when the patch was last applied, not a property of the change
    sed -i '1,/^$/{/^Date: /d}' "$f"
    mv "$f" "$root/vendor/patches/$name/$(basename "$f" | tr '[:upper:]' '[:lower:]')"
  done
  rm -rf "$out"
}

cmd_edit() {
  check_crate "$1"
  local repo="$cache/edit-$1"
  if [ -d "$repo/.git" ] && [ "${2:-}" != --fresh ]; then
    echo "$repo exists; its commits are kept (edit $1 --fresh starts over)" >&2
    echo "$repo"
    return 0
  fi
  new_repo "$repo" "$1"
  commit_base "$repo" "$1" "$(vendored_version "$1")"
  apply_series "$repo" "$1"
  echo "$repo"
}

# what is left after a crate is at a new release
print_left_to_do() {
  cat <<EOF
$1 is at $2.${emptied:+ Already in the release, dropped from the series: $emptied.}
Left to do (docs/decisions/0005-vendored-patch-series.md, "Decision"):
  - the pins: root Cargo.toml and Cargo.lock (vendor/crates.toml is written)
  - internal API fixes, and patches the release made unneeded (tools/vendor.sh drop)
EOF
}

# the series is what lies above the repo's atria-base; a repo rebased onto a new release pins that release
cmd_export() {
  check_crate "$1"
  [ -d "$2/.git" ] || die "$2 is not a git repo"
  local name=$1 version sha
  version=$(git -C "$2" log -1 --format=%s atria-base 2>/dev/null) || die "$2 has no atria-base tag: it is not a repo made by edit or upgrade"
  version=${version#"$name "}
  if [ "$version" != "$(vendored_version "$name")" ]; then
    sha=$(sha256sum "$(fetch_crate "$name" "$version")" | cut -d' ' -f1)
    write_series "$name" "$2"
    pin_set "$name" "$version" "$sha"
    cmd_refresh "$name"
    print_left_to_do "$name" "$version"
  else
    write_series "$name" "$2"
    cmd_refresh "$name"
  fi
}

cmd_upgrade() {
  check_crate "$1"
  local name=$1 version=$2 repo="$cache/upgrade-$1-$2"
  [ ! -d "$repo/.git/rebase-merge" ] || die "$repo has a rebase in progress: resolve it there and export, or delete the directory to start over"
  if rebase_series "$name" "$version" "$repo"; then
    pin_set "$name" "$version" "$(sha256sum "$(fetch_crate "$name" "$version")" | cut -d' ' -f1)"
    write_series "$name" "$repo"
    build_vendor "$name"
    print_left_to_do "$name" "$version"
  else
    echo "conflict rebasing vendor/patches/$name onto $name $version" >&2
    echo "  repo:  $repo" >&2
    echo "  patch: $conflict_patch" >&2
    echo "  files: $conflict_files" >&2
    echo "  resolve there, then: git rebase --continue; tools/vendor.sh export $name $repo" >&2
    echo "  (the checkout is unchanged; the series was not exported)" >&2
    return 1
  fi
}

cmd_drop() {
  check_crate "$1"
  local dir="$root/vendor/patches/$1" matches
  mapfile -t matches < <(find "$dir" -maxdepth 1 -name "*$2*.patch" | LC_ALL=C sort)
  [ "${#matches[@]}" -eq 1 ] || die "$2 names ${#matches[@]} patches of $1, not one"
  local saved
  saved=$(mktemp)
  cp "${matches[0]}" "$saved"
  rm "${matches[0]}"
  if ! (cmd_refresh "$1"); then
    cp "$saved" "${matches[0]}"
    rm -f "$saved"
    die "the later patches of $1 need $2; nothing dropped"
  fi
  rm -f "$saved"
  echo "dropped $(basename "${matches[0]}") and refreshed vendor/$1"
}

# prints "up to date", "rebases cleanly onto X" or "conflicts in ..."; returns 1 on a conflict
cmd_try() {
  check_crate "$1"
  local name=$1 version=$2 repo="$cache/try-$1"
  if [ "$version" = "$(vendored_version "$name")" ]; then
    echo "$name: up to date ($version)"
    return 0
  fi
  if rebase_series "$name" "$version" "$repo"; then
    echo "$name: rebases cleanly onto $version${emptied:+ (already in the release: $emptied)}"
  else
    echo "$name: conflicts in $conflict_patch: $conflict_files (onto $version)"
    return 1
  fi
}

# the newest release that is neither yanked nor a prerelease, in the vendored version's major line
newest_release() {
  local name=$1 current major
  current=$(vendored_version "$name")
  major=${current%%.*}
  curl -fsSL "https://index.crates.io/$(index_path "$name")" |
    sed -n 's/.*"vers":"\([^"]*\)".*"yanked":false.*/\1/p' |
    grep -E "^$major\.[0-9]+\.[0-9]+$" | sort -V | tail -n1
}

cmd_probe() {
  local name newest failed=0
  for name in "${crates[@]}"; do
    newest=$(newest_release "$name") || die "cannot read the newest $name release from crates.io"
    [ -n "$newest" ] || die "no release of $name in the vendored major line"
    cmd_try "$name" "$newest" || failed=1
  done
  return $failed
}

# rebases the series onto <version> in a scratch repo; sets emptied (the patches the release already contains) or,
# on a conflict, conflict_patch and conflict_files
rebase_series() {
  local name=$1 version=$2 repo=$3 old new tip
  conflict_patch=""
  conflict_files=""
  emptied=""
  new_repo "$repo" "$name"
  commit_base "$repo" "$name" "$(vendored_version "$name")"
  old=$(git -C "$repo" rev-parse HEAD)
  apply_series "$repo" "$name"
  git -C "$repo" branch -q series
  git -C "$repo" checkout -q --detach "$old"
  git -C "$repo" rm -rq -f --ignore-unmatch . >/dev/null
  git -C "$repo" clean -fdxq
  commit_base "$repo" "$name" "$version"
  new=$(git -C "$repo" rev-parse HEAD)
  git -C "$repo" checkout -q series
  tip=$(git -C "$repo" rev-parse HEAD)
  if git -C "$repo" rebase -q --onto "$new" "$old" >/dev/null 2>&1; then
    # a change the release already contains merges to nothing, and git drops the commit
    emptied=$(comm -23 <(git -C "$repo" log --format=%s "$old..$tip" | sort) <(git -C "$repo" log --format=%s "$new..HEAD" | sort) | paste -sd, -)
    return 0
  fi
  conflict_patch=$(git -C "$repo" log -1 --format=%s REBASE_HEAD 2>/dev/null || echo "?")
  conflict_files=$(git -C "$repo" diff --name-only --diff-filter=U | tr '\n' ' ')
  return 1
}

cmd_verify() {
  local name published failed=0
  for name in "${crates[@]}"; do
    published=$(index_checksum "$name" "$(vendored_version "$name")")
    if [ "$published" != "$(pin "$name" sha256)" ]; then
      echo "vendor/crates.toml: $name $(vendored_version "$name") is $(pin "$name" sha256), crates.io says ${published:-nothing}" >&2
      failed=1
    fi
  done
  return $failed
}

usage() {
  sed -n '2,14p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 2
}

[ $# -ge 1 ] || usage
command=$1
shift
case $command in
  refresh) cmd_refresh "$@" ;;
  edit) [ $# -ge 1 ] && [ $# -le 2 ] || usage; cmd_edit "$@" ;;
  export) [ $# -eq 2 ] || usage; cmd_export "$@" ;;
  upgrade) [ $# -eq 2 ] || usage; cmd_upgrade "$@" ;;
  drop) [ $# -eq 2 ] || usage; cmd_drop "$@" ;;
  try) [ $# -eq 2 ] || usage; cmd_try "$@" ;;
  probe) [ $# -eq 0 ] || usage; cmd_probe ;;
  verify) [ $# -eq 0 ] || usage; cmd_verify ;;
  *) usage ;;
esac

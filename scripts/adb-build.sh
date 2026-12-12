#!/usr/bin/env bash
# Builds adb and fastboot for arm64 Linux from AOSP's platform-tools sources and packs them as the
# `platform-tools` package `emu -provision` installs (#2238). Google ships none for arm64 Linux.
#
# The recipe is nmeum/android-tools (Apache-2.0, a CMake build of AOSP's adb and fastboot sources,
# vendored as submodules at the platform-tools tag), at the tag `android_tools=` in
# crates/emu-sdk/adb-pin.txt, linked statically so the binary needs no glibc beyond the host's
# kernel. A version bump edits that file and nothing else.
#
# usage: scripts/adb-build.sh [OUT_DIR]   (default: target/adb)
# Writes OUT_DIR/<asset> and prints its size, sha256 and sha1: the three pin lines to commit.
# Needs on Ubuntu 24.04: build-essential cmake ninja-build git pkg-config zip golang-go perl
# libprotobuf-dev protobuf-compiler libabsl-dev libbrotli-dev liblz4-dev libzstd-dev libgtest-dev
# libpcre2-dev libusb-1.0-0-dev (CI installs them).
set -euo pipefail
# Provisioning downloads Android SDK packages under the Android SDK License (https://developer.android.com/studio/terms);
# this unattended script accepts it (#3029).
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1

root=$(cd "$(dirname "$0")/.." && pwd)
pin=$root/crates/emu-sdk/adb-pin.txt
out=${1:-$root/target/adb}

key() { sed -n "s/^$1=//p" "$pin" | head -n1; }
version=$(key version)
tools=$(key android_tools)
asset=$(key asset)
[[ -n $version && -n $tools && -n $asset ]] || {
  echo "adb-build: $pin lacks version, android_tools or asset" >&2
  exit 1
}
[[ $(uname -s)-$(uname -m) == Linux-aarch64 ]] || echo "adb-build: warning: this is not arm64 Linux; the archive won't run there" >&2

# A fixed path: build paths leak into binaries, so a random one is a different archive each run.
work=${TMPDIR:-/tmp}/simee-adb-build
rm -rf "$work"
mkdir -p "$work"
trap 'rm -rf "$work"' EXIT
src=$work/android-tools
git clone --quiet --depth 1 --branch "$tools" --recurse-submodules --shallow-submodules \
  https://github.com/nmeum/android-tools.git "$src"
git -C "$src" rev-parse HEAD | sed 's/^/android-tools commit /'

# The sources' patches apply with `git am`, which wants an identity.
export GIT_AUTHOR_NAME=simee GIT_AUTHOR_EMAIL=noreply@localhost GIT_COMMITTER_NAME=simee GIT_COMMITTER_EMAIL=noreply@localhost

# Reproducible: no build paths or timestamps in the binaries.
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git -C "$src" log -1 --format=%ct)}
cmake -S "$src" -B "$work/build" -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_EXE_LINKER_FLAGS=-static \
  -DCMAKE_C_FLAGS="-ffile-prefix-map=$work=." \
  -DCMAKE_CXX_FLAGS="-ffile-prefix-map=$work=." \
  -DANDROID_TOOLS_USE_BUNDLED_LIBUSB=ON \
  -DANDROID_TOOLS_USE_BUNDLED_FMT=ON \
  -DANDROID_TOOLS_USE_BUNDLED_CORROSION=ON \
  -DANDROID_TOOLS_LIBUSB_ENABLE_UDEV=OFF \
  -DCMAKE_CXX_STANDARD_LIBRARIES="-lbrotlicommon" \
  -DBUILD_SHARED_LIBS=OFF
# CMake finds protobuf, brotli, lz4, pcre2 and zstd as shared objects by absolute path, which a
# static link refuses: name their archives (the -dev packages ship both) instead. An archive is
# read once, so libbrotlicommon.a, which libbrotlidec.a needs, is also named last (above).
sed -E -i 's#(/usr/lib/[a-z0-9_-]+/lib[A-Za-z0-9_+.-]+)\.so( |$)#\1.a\2#g' "$work/build/build.ninja"
cmake --build "$work/build" --target adb fastboot

pkg=$work/pkg/platform-tools
mkdir -p "$pkg"
for bin in adb fastboot; do
  install -m 0755 "$(find "$work/build" -type f -name "$bin" -perm -u+x | head -n1)" "$pkg/$bin"
  strip "$pkg/$bin"
done
printf 'Pkg.Path=platform-tools\nPkg.Revision=%s\nPkg.Desc=Android SDK Platform-Tools, built by simee from AOSP sources (android-tools %s)\n' \
  "$version" "$tools" >"$pkg/source.properties"
cp "$src/LICENSE" "$pkg/LICENSE" 2>/dev/null || true
cp "$src/NOTICE" "$pkg/NOTICE.txt" 2>/dev/null || true
# Every third_party license that ships in the sources, beside the binaries.
mkdir -p "$pkg/licenses"
find "$src/vendor" "$src/vendor/libusb" -maxdepth 3 -type f \( -iname 'LICENSE*' -o -iname 'NOTICE*' -o -iname 'COPYING*' \) 2>/dev/null |
  while read -r f; do cp "$f" "$pkg/licenses/$(echo "${f#"$src"/}" | tr / _)"; done

# A binary that isn't static, or isn't this version, is not published.
for bin in adb fastboot; do
  linked=$(ldd "$pkg/$bin" 2>&1 || true)
  if grep -qv 'not a dynamic executable' <<<"$linked"; then
    echo "adb-build: $bin is dynamically linked" >&2
    exit 1
  fi
done
"$pkg/adb" version | tee "$work/adb-version"
grep -q "Version $version-" "$work/adb-version" || {
  echo "adb-build: adb reports a version other than $version" >&2
  exit 1
}

mkdir -p "$out"
rm -f "$out/$asset"
# Fixed order, times and modes, so the same sources give the same archive.
(cd "$work/pkg" && find platform-tools -exec touch -d "@$SOURCE_DATE_EPOCH" {} + && find platform-tools -type f | LC_ALL=C sort | zip -X -q "$out/$asset" -@)
echo "asset  $out/$asset"
echo "size=$(wc -c <"$out/$asset" | tr -d ' ')"
echo "sha256=$(sha256sum "$out/$asset" | cut -d' ' -f1)"
echo "sha1=$(sha1sum "$out/$asset" | cut -d' ' -f1)"

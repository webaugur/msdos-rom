#!/usr/bin/env bash
# Reproducible MS-DOS 4.00 build from Microsoft's MIT-licensed source release.
#   1. fetch github.com/microsoft/MS-DOS at a pinned commit into work/MS-DOS
#   2. force CRLF line endings (git attributes) and apply patches/*.patch
#   3. run the original 1988 tools (NMAKE/MASM/LINK/EXE2BIN/CL) under headless DOSBox-X
#   4. copy the binaries to work/bin
# Then `make` packages the floppy image and option ROMs.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
MSDOS_REPO=${MSDOS_REPO:-https://github.com/microsoft/MS-DOS.git}
MSDOS_COMMIT=${MSDOS_COMMIT:-2d04cacc5322951f187bb17e017c12920ac8ebe2}
work="$here/work"; src="$work/MS-DOS"; v40="$src/v4.0"

need() { command -v "$1" >/dev/null || { echo "missing tool: $1 ($2)" >&2; exit 1; }; }
need git git; need dosbox-x "apt install dosbox-x"

mkdir -p "$work"
if [ ! -d "$src/.git" ]; then
  git init -q "$src"
  git -C "$src" remote add origin "$MSDOS_REPO"
fi
git -C "$src" fetch -q --depth 1 origin "$MSDOS_COMMIT"
cp "$here/dos/attributes" "$src/.git/info/attributes"
# Re-checkout everything so the CRLF attributes take effect, then patch.
git -C "$src" checkout -q -f "$MSDOS_COMMIT"
git -C "$src" clean -qfdx
rm -rf "$src/v4.0" && git -C "$src" checkout -q -- v4.0
for p in "$here"/patches/*.patch; do
  echo "applying $(basename "$p")"
  git -C "$src" apply --whitespace=nowarn "$p"
done

sed "s#@V40@#$v40#" "$here/dos/build.bat.in" > "$work/build.bat"
echo "building MS-DOS 4.00 under DOSBox-X (about a minute)..."
SDL_VIDEODRIVER=dummy SDL_AUDIODRIVER=dummy timeout "${BUILD_TIMEOUT:-1800}" \
  dosbox-x -silent -nomenu -conf "$here/dos/dosbox-x.conf" "$work/build.bat" > "$work/dosbox.log" 2>&1
cp "$v40/BUILD.LOG" "$work/BUILD.LOG"
rm -rf "$work/bin"; mkdir -p "$work/bin"
cp "$v40"/src/OUT/* "$work/bin/"
cp "$v40/src/BOOT/MSBOOT.BIN" "$work/bin/MSBOOT.BIN"
for f in IO.SYS MSDOS.SYS COMMAND.COM MSBOOT.BIN; do
  [ -s "$work/bin/$f" ] || { echo "build failed: $f missing; see work/BUILD.LOG" >&2; exit 1; }
done
ls -l "$work/bin/IO.SYS" "$work/bin/MSDOS.SYS" "$work/bin/COMMAND.COM"
echo "OK: binaries in work/bin"

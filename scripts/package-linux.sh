#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
ARCH="$(uname -m)"
OUT_DIR="$ROOT_DIR/dist/AeonFluxPlayer-linux-${ARCH}"
TAR_PATH="$ROOT_DIR/dist/AeonFluxPlayer-linux-${ARCH}.tar.gz"

echo "==> Building release binary (Linux $ARCH)..."
cargo build --release --manifest-path "$ROOT_DIR/Cargo.toml"

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR/lib" "$OUT_DIR/portable_data"

cp "$ROOT_DIR/target/release/aeonflux-player" "$OUT_DIR/aeonflux-player"
chmod +x "$OUT_DIR/aeonflux-player"

echo "==> Bundling libmpv and non-core shared libraries into lib/..."
python3 - "$OUT_DIR/aeonflux-player" "$OUT_DIR/lib" <<'PY'
import os, re, shutil, subprocess, sys

exe_path = sys.argv[1]
lib_dir = sys.argv[2]

# Keep core glibc, GPU/OpenGL/Wayland/X11/audio system libraries from the host OS.
EXCLUDE_PREFIXES = (
    "linux-vdso", "ld-linux", "libc.so", "libm.so", "libdl.so", "librt.so",
    "libpthread.so", "libresolv.so", "libgcc_s.so", "libstdc++.so",
    "libGL", "libEGL", "libGLX", "libGLdispatch", "libOpenGL", "libdrm",
    "libX11", "libXext", "libXrandr", "libXi", "libXcursor", "libXfixes",
    "libxcb", "libwayland", "libxkbcommon", "libasound", "libpulse", "libpipewire",
    "libdbus", "libudev", "libfontconfig", "libfreetype", "libglib", "libgobject",
    "libgio", "libgtk", "libgdk", "libpango", "libcairo",
)

def ldd_deps(path):
    out = subprocess.check_output(["ldd", path], text=True)
    res = []
    for line in out.splitlines():
        m = re.search(r"^\s*(\S+)\s+=>\s+(\S+)\s+\(", line)
        if m:
            res.append((m.group(1), m.group(2)))
    return res

seen = set()
queue = [exe_path]
while queue:
    cur = queue.pop(0)
    for soname, fullpath in ldd_deps(cur):
        if soname in seen or not os.path.exists(fullpath):
            continue
        if any(soname.startswith(p) for p in EXCLUDE_PREFIXES):
            continue
        seen.add(soname)
        dest = os.path.join(lib_dir, soname)
        shutil.copy2(os.path.realpath(fullpath), dest)
        os.chmod(dest, 0o755)
        queue.append(dest)

print(f"Bundled {len(seen)} Linux shared libraries into {lib_dir}.")
PY

cat > "$OUT_DIR/run-portable.sh" <<'SH'
#!/usr/bin/env bash
DIR="$(cd "$(dirname "$0")" && pwd)"
export LD_LIBRARY_PATH="$DIR/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec "$DIR/aeonflux-player" --portable "$@"
SH
chmod +x "$OUT_DIR/run-portable.sh"

rm -f "$TAR_PATH"
tar -C "$ROOT_DIR/dist" -czf "$TAR_PATH" "$(basename "$OUT_DIR")"

echo "==> Done!"
echo "    Portable folder: $OUT_DIR"
echo "    Portable tar.gz: $TAR_PATH"

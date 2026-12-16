#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
ARCH="$(uname -m)"
OUT_ROOT="$ROOT_DIR/dist/macos"
APP_NAME="AeonFlux Player.app"
APP_DIR="$OUT_ROOT/$APP_NAME"
BIN_NAME="aeonflux-player"
ZIP_PATH="$ROOT_DIR/dist/AeonFluxPlayer-macos-${ARCH}.zip"

export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"

echo "==> Building release binary ($ARCH)..."
cargo build --release --manifest-path "$ROOT_DIR/Cargo.toml"

rm -rf "$OUT_ROOT"
mkdir -p "$APP_DIR/Contents/MacOS" \
         "$APP_DIR/Contents/Frameworks" \
         "$APP_DIR/Contents/Resources" \
         "$OUT_ROOT/portable_data"

cp "$ROOT_DIR/target/release/$BIN_NAME" "$APP_DIR/Contents/MacOS/$BIN_NAME"
chmod +x "$APP_DIR/Contents/MacOS/$BIN_NAME"

echo "==> Generating AeonFlux.icns app icon..."
python3 - "$APP_DIR/Contents/Resources/AeonFlux.icns" <<'PY'
import math, struct, sys, zlib

out_icns = sys.argv[1]

def render_png(size):
    W = H = size
    raw = bytearray()
    cx, cy = W * 0.5, H * 0.5
    for y in range(H):
        raw.append(0)
        ny = (y - cy) / (H * 0.46)
        for x in range(W):
            nx = (x - cx) / (W * 0.46)
            sq = (abs(nx) ** 5 + abs(ny) ** 5) ** 0.2
            if sq > 1.0:
                raw.extend((0, 0, 0, 0))
                continue

            edge_a = max(0.0, min(1.0, (1.0 - sq) * 42.0))
            t = y / H
            r = 12.0 + 10.0 * (1.0 - t)
            g = 15.0 + 14.0 * (1.0 - t)
            b = 26.0 + 22.0 * (1.0 - t)

            d_glow = math.hypot(nx + 0.30, ny + 0.30)
            glow = max(0.0, 1.0 - d_glow * 0.9) ** 2.2
            r += 20.0 * glow
            g += 110.0 * glow
            b += 210.0 * glow

            if sq > 0.94:
                rim = max(0.0, 1.0 - abs(sq - 0.97) * 35.0) * (0.45 + 0.35 * max(0.0, -ny))
                r += 210.0 * rim
                g += 225.0 * rim
                b += 255.0 * rim

            d_orb = math.hypot(nx, ny)
            if d_orb < 0.56:
                orb_a = max(0.0, min(1.0, (0.56 - d_orb) * 35.0))
                h_glow = max(0.0, 1.0 - math.hypot(nx + 0.16, ny + 0.18) * 1.55)
                or_r = 10.0 + 55.0 * h_glow
                or_g = 132.0 + 92.0 * h_glow
                or_b = 255.0
                r = r * (1.0 - orb_a) + or_r * orb_a
                g = g * (1.0 - orb_a) + or_g * orb_a
                b = b * (1.0 - orb_a) + or_b * orb_a

                if d_orb > 0.50:
                    orim = max(0.0, 1.0 - abs(d_orb - 0.535) * 45.0) * 0.55
                    r = r * (1.0 - orim) + 255.0 * orim
                    g = g * (1.0 - orim) + 255.0 * orim
                    b = b * (1.0 - orim) + 255.0 * orim

            px, py = nx, ny
            if px >= -0.15 and py <= (0.28 - px) * (0.25 / 0.43) and py >= -(0.28 - px) * (0.25 / 0.43):
                r, g, b = 250.0, 252.0, 255.0

            raw.extend((
                max(0, min(255, int(r))),
                max(0, min(255, int(g))),
                max(0, min(255, int(b))),
                max(0, min(255, int(edge_a * 255.0))),
            ))

    def chunk(tag, data):
        return struct.pack("!I", len(data)) + tag + data + struct.pack("!I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    ihdr = struct.pack("!IIBBBBB", W, H, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(bytes(raw), 6)) + chunk(b"IEND", b"")

body = bytearray()
for icon_type, sz in [(b"ic07", 128), (b"ic08", 256), (b"ic09", 512)]:
    png_data = render_png(sz)
    body.extend(icon_type + struct.pack("!I", len(png_data) + 8) + png_data)

icns = b"icns" + struct.pack("!I", len(body) + 8) + bytes(body)
with open(out_icns, "wb") as f:
    f.write(icns)
PY

APP_VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$ROOT_DIR/Cargo.toml" | head -n 1)"
APP_VERSION="${APP_VERSION:-0.1.0}"

cat > "$APP_DIR/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>AeonFlux Player</string>
    <key>CFBundleExecutable</key>
    <string>aeonflux-player</string>
    <key>CFBundleIconFile</key>
    <string>AeonFlux</string>
    <key>CFBundleIdentifier</key>
    <string>dev.aeonflux.player</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>AeonFlux Player</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${APP_VERSION}</string>
    <key>CFBundleVersion</key>
    <string>1</string>
    <key>LSMinimumSystemVersion</key>
    <string>12.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSRequiresAquaSystemAppearance</key>
    <false/>
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key>
            <string>Media and Playlists</string>
            <key>CFBundleTypeRole</key>
            <string>Viewer</string>
            <key>CFBundleTypeExtensions</key>
            <array>
                <string>mp4</string>
                <string>mkv</string>
                <string>mov</string>
                <string>avi</string>
                <string>webm</string>
                <string>ts</string>
                <string>m3u</string>
                <string>m3u8</string>
                <string>pls</string>
                <string>mp3</string>
                <string>flac</string>
            </array>
        </dict>
    </array>
</dict>
</plist>
PLIST

echo "==> Recursively bundling libmpv and all transitive dylibs..."
python3 - "$APP_DIR/Contents/MacOS/$BIN_NAME" "$APP_DIR/Contents/Frameworks" <<'PY'
import os, shutil, subprocess, sys

exe_path = sys.argv[1]
fw_dir = sys.argv[2]

def otool_deps(path):
    out = subprocess.check_output(["otool", "-L", path], text=True)
    deps = []
    for line in out.splitlines()[1:]:
        dep = line.strip().split(" (", 1)[0]
        if dep:
            deps.append(dep)
    return deps

def otool_rpaths(path):
    out = subprocess.check_output(["otool", "-l", path], text=True)
    rpaths = []
    lines = out.splitlines()
    for i, line in enumerate(lines):
        if "cmd LC_RPATH" in line:
            for j in range(i + 1, min(i + 6, len(lines))):
                s = lines[j].strip()
                if s.startswith("path "):
                    rpaths.append(s[5:].split(" (offset", 1)[0])
                    break
    return rpaths

def is_system(dep):
    return (
        dep.startswith("/System/")
        or dep.startswith("/usr/lib/")
        or dep.startswith("@executable_path/")
        or dep.startswith("@loader_path/")
    )

def resolve_dep(dep, parent_real_path, parent_rpaths):
    if dep.startswith("@rpath/"):
        rel = dep[len("@rpath/"):]
        for rp in parent_rpaths + ["/opt/homebrew/lib", "/usr/local/lib", os.path.dirname(parent_real_path)]:
            cand = os.path.join(rp, rel)
            if os.path.exists(cand):
                return cand
        return None
    if dep.startswith("@loader_path/"):
        rel = dep[len("@loader_path/"):]
        cand = os.path.join(os.path.dirname(parent_real_path), rel)
        return cand if os.path.exists(cand) else None
    return dep if os.path.exists(dep) else None

# Queue of (bundled_path, original_real_path, is_main_exe)
bundled = {}  # basename -> bundled_path
queue = [(exe_path, os.path.realpath(exe_path), True)]
processed = set()

while queue:
    cur_bundled, cur_orig_real, is_exe = queue.pop(0)
    if cur_bundled in processed:
        continue
    processed.add(cur_bundled)

    rpaths = otool_rpaths(cur_orig_real)
    deps = otool_deps(cur_bundled)
    # First entry of a dylib's otool -L is its own install ID; skip self-ID
    if not is_exe and deps:
        deps = deps[1:]

    for dep in deps:
        if is_system(dep):
            continue
        resolved = resolve_dep(dep, cur_orig_real, rpaths)
        if not resolved:
            print(f"WARNING: could not resolve {dep} referenced by {cur_bundled}", file=sys.stderr)
            continue
        base = os.path.basename(dep)
        target = os.path.join(fw_dir, base)
        if base not in bundled:
            real_src = os.path.realpath(resolved)
            shutil.copy2(real_src, target)
            os.chmod(target, 0o755)
            subprocess.check_call(["install_name_tool", "-id", f"@loader_path/{base}", target])
            bundled[base] = (target, real_src)
            queue.append((target, real_src, False))

        new_ref = f"@executable_path/../Frameworks/{base}" if is_exe else f"@loader_path/{base}"
        subprocess.check_call(["install_name_tool", "-change", dep, new_ref, cur_bundled])

# Strip absolute Homebrew/local rpaths from the main executable so it is 100% self-contained
for rp in otool_rpaths(exe_path):
    if rp.startswith("/opt/homebrew") or rp.startswith("/usr/local"):
        subprocess.run(["install_name_tool", "-delete_rpath", rp, exe_path], check=False)

# Verify ZERO external /opt/homebrew, /usr/local, or unresolved @rpath references remain anywhere
bad = []
for p in [exe_path] + [v[0] for v in bundled.values()]:
    for dep in otool_deps(p):
        if dep.startswith("/opt/homebrew") or dep.startswith("/usr/local") or dep.startswith("@rpath/"):
            bad.append((p, dep))

if bad:
    for p, dep in bad:
        print(f"ERROR: unrewritten reference in {p}: {dep}", file=sys.stderr)
    sys.exit(1)

print(f"Bundled {len(bundled)} dynamic libraries with 0 external Homebrew/local references.")
PY

# Report minimum macOS version required across bundled dylibs and sync Info.plist
MAX_MINOS="$(python3 - "$APP_DIR/Contents/MacOS/$BIN_NAME" "$APP_DIR/Contents/Frameworks" <<'PY'
import glob, os, re, subprocess, sys

exe_path, fw_dir = sys.argv[1], sys.argv[2]
files = [exe_path] + sorted(glob.glob(os.path.join(fw_dir, "*.dylib")))
best = (12, 0)
for f in files:
    out = subprocess.check_output(["otool", "-l", f], text=True)
    m = re.search(r"minos\s+(\d+)\.(\d+)", out)
    if m:
        ver = (int(m.group(1)), int(m.group(2)))
        if ver > best:
            best = ver
print(f"{best[0]}.{best[1]}")
PY
)"
/usr/libexec/PlistBuddy -c "Set :LSMinimumSystemVersion ${MAX_MINOS}" "$APP_DIR/Contents/Info.plist"
echo "==> Bundled minimum macOS version (LSMinimumSystemVersion): ${MAX_MINOS}"

ENTITLEMENTS="$ROOT_DIR/scripts/macos-entitlements.plist"
SIGN_ID="${APPLE_SIGNING_IDENTITY:-}"

if [ -n "$SIGN_ID" ]; then
    echo "==> Signing bundle inside-out with Developer ID ($SIGN_ID) + Hardened Runtime..."
    find "$APP_DIR/Contents/Frameworks" -type f -name "*.dylib" -print0 | while IFS= read -r -d '' dylib; do
        codesign --force --options runtime --timestamp --sign "$SIGN_ID" "$dylib"
    done
    codesign --force --options runtime --timestamp --entitlements "$ENTITLEMENTS" --sign "$SIGN_ID" "$APP_DIR/Contents/MacOS/$BIN_NAME"
    codesign --force --options runtime --timestamp --entitlements "$ENTITLEMENTS" --sign "$SIGN_ID" "$APP_DIR"
else
    echo "==> Ad-hoc code signing bundle inside-out (no APPLE_SIGNING_IDENTITY set)..."
    find "$APP_DIR/Contents/Frameworks" -type f -name "*.dylib" -print0 | while IFS= read -r -d '' dylib; do
        codesign --force --sign - "$dylib"
    done
    codesign --force --sign - "$APP_DIR/Contents/MacOS/$BIN_NAME"
    codesign --force --sign - "$APP_DIR"
fi

codesign --verify --deep --strict "$APP_DIR"

echo "==> Creating portable archive $ZIP_PATH..."
rm -f "$ZIP_PATH"
(cd "$OUT_ROOT" && ditto -c -k --sequesterRsrc --keepParent "$APP_NAME" "$ZIP_PATH")

if [ -n "$SIGN_ID" ] && [ -n "${APPLE_NOTARY_KEY_PATH:-}" ] && [ -n "${APPLE_NOTARY_KEY_ID:-}" ] && [ -n "${APPLE_NOTARY_ISSUER_ID:-}" ]; then
    echo "==> Submitting to Apple Notarization service..."
    xcrun notarytool submit "$ZIP_PATH" \
        --key "$APPLE_NOTARY_KEY_PATH" \
        --key-id "$APPLE_NOTARY_KEY_ID" \
        --issuer "$APPLE_NOTARY_ISSUER_ID" \
        --wait
    echo "==> Stapling notarization ticket to $APP_NAME..."
    xcrun stapler staple "$APP_DIR"
    xcrun stapler validate "$APP_DIR"
    spctl --assess --type execute --verbose=2 "$APP_DIR"
    rm -f "$ZIP_PATH"
    (cd "$OUT_ROOT" && ditto -c -k --sequesterRsrc --keepParent "$APP_NAME" "$ZIP_PATH")
fi

ZIP_ENTRIES="$(unzip -Z1 "$ZIP_PATH")"
if ! grep -qxF "${APP_NAME}/Contents/MacOS/${BIN_NAME}" <<< "$ZIP_ENTRIES"; then
    echo "ERROR: $ZIP_PATH is missing ${APP_NAME}/ top-level bundle directory!" >&2
    exit 1
fi

echo "==> Done!"
echo "    Portable app: $APP_DIR"
echo "    Portable zip: $ZIP_PATH"

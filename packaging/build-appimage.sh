#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

VERSION="${1:-}"
if [ -z "$VERSION" ]; then
  VERSION="v$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n 1)"
fi
# Strip leading 'v' only for display where appropriate, keep tag in filename
SAFE_VER="${VERSION#v}"
BIN_PATH="$ROOT_DIR/target/release/ribbonmux"

if [ ! -x "$BIN_PATH" ]; then
  echo "Error: Release binary not found at $BIN_PATH. Run 'cargo build --release' first." >&2
  exit 1
fi

APPDIR="$ROOT_DIR/RibbonMux.AppDir"
DIST_DIR="$ROOT_DIR/dist"
rm -rf "$APPDIR"
mkdir -p \
  "$APPDIR/usr/bin" \
  "$APPDIR/usr/share/applications" \
  "$APPDIR/usr/share/icons/hicolor/scalable/apps" \
  "$DIST_DIR"

# Install binary (strip debug symbols if strip is available)
cp "$BIN_PATH" "$APPDIR/usr/bin/ribbonmux"
chmod +x "$APPDIR/usr/bin/ribbonmux"
if command -v strip >/dev/null 2>&1; then
  strip --strip-unneeded "$APPDIR/usr/bin/ribbonmux" || true
fi

# Install desktop entry and icons (PNG for .DirIcon + 256x256, SVG for scalable)
cp "$ROOT_DIR/packaging/dev.reiuiji.ribbonmux.desktop" "$APPDIR/usr/share/applications/dev.reiuiji.ribbonmux.desktop"
cp "$ROOT_DIR/packaging/dev.reiuiji.ribbonmux.desktop" "$APPDIR/dev.reiuiji.ribbonmux.desktop"
cp "$ROOT_DIR/packaging/ribbonmux.svg" "$APPDIR/usr/share/icons/hicolor/scalable/apps/ribbonmux.svg"

if command -v rsvg-convert >/dev/null 2>&1; then
  mkdir -p "$APPDIR/usr/share/icons/hicolor/256x256/apps"
  rsvg-convert -w 256 -h 256 "$ROOT_DIR/packaging/ribbonmux.svg" -o "$APPDIR/ribbonmux.png"
  cp "$APPDIR/ribbonmux.png" "$APPDIR/usr/share/icons/hicolor/256x256/apps/ribbonmux.png"
  cp "$APPDIR/ribbonmux.png" "$APPDIR/.DirIcon"
else
  cp "$ROOT_DIR/packaging/ribbonmux.svg" "$APPDIR/ribbonmux.svg"
  cp "$ROOT_DIR/packaging/ribbonmux.svg" "$APPDIR/.DirIcon"
fi

if command -v desktop-file-validate >/dev/null 2>&1; then
  desktop-file-validate "$APPDIR/dev.reiuiji.ribbonmux.desktop"
fi

# Create AppRun entrypoint
cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
set -e
HERE="$(dirname "$(readlink -f "$0")")"
export PATH="$HERE/usr/bin:$PATH"
exec "$HERE/usr/bin/ribbonmux" "$@"
EOF
chmod +x "$APPDIR/AppRun"

# Locate or download appimagetool
TOOL_BIN=""
if command -v appimagetool >/dev/null 2>&1; then
  TOOL_BIN="$(command -v appimagetool)"
else
  CACHE_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/ribbonmux-build"
  mkdir -p "$CACHE_DIR"
  TOOL_BIN="$CACHE_DIR/appimagetool-x86_64.AppImage"
  if [ ! -x "$TOOL_BIN" ]; then
    echo "Downloading appimagetool-x86_64.AppImage..."
    curl -fsSL -o "$TOOL_BIN" \
      "https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage"
    chmod +x "$TOOL_BIN"
  fi
fi

OUT_APPIMAGE="$DIST_DIR/RibbonMux-v${SAFE_VER}-x86_64.AppImage"
rm -f "$OUT_APPIMAGE" "$OUT_APPIMAGE.sha256"

# Use --appimage-extract-and-run when TOOL_BIN is an AppImage (works in CI/containers without FUSE)
if [[ "$TOOL_BIN" == *.AppImage ]]; then
  ARCH=x86_64 "$TOOL_BIN" --appimage-extract-and-run --no-appstream "$APPDIR" "$OUT_APPIMAGE"
else
  ARCH=x86_64 "$TOOL_BIN" --no-appstream "$APPDIR" "$OUT_APPIMAGE"
fi

chmod +x "$OUT_APPIMAGE"
(cd "$DIST_DIR" && sha256sum "$(basename "$OUT_APPIMAGE")" > "$(basename "$OUT_APPIMAGE").sha256")

rm -rf "$APPDIR"
echo "Built AppImage: $OUT_APPIMAGE"
cat "$OUT_APPIMAGE.sha256"

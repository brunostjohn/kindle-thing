#!/usr/bin/env bash
set -euo pipefail
cd "$(cd "$(dirname "$0")/.." && pwd)"

build_profile=release
binary_folder=release
target=""
appimagetool_bin="${APPIMAGETOOL:-}"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --debug)
      build_profile=dev
      binary_folder=debug
      shift
      ;;
    --target)
      target="$2"
      shift 2
      ;;
    --appimagetool)
      appimagetool_bin="$2"
      shift 2
      ;;
    *)
      echo "Unknown option: $1" >&2
      echo "Usage: $0 [--debug] [--target x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu] [--appimagetool path]" >&2
      exit 1
      ;;
  esac
done

export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$PWD=. --remap-path-prefix=$HOME=~"

if [[ -n "$target" ]]; then
  cargo build --locked --profile "$build_profile" --target "$target"
  binary_path="target/$target/$binary_folder/kindle-thing"
  case "$target" in
    x86_64-unknown-linux-gnu)  appimage_arch="x86_64";  arch_label="amd64" ;;
    aarch64-unknown-linux-gnu) appimage_arch="aarch64"; arch_label="aarch64" ;;
    *)
      echo "Unsupported Linux target: $target" >&2
      exit 1
      ;;
  esac
else
  cargo build --locked --profile "$build_profile"
  binary_path="target/$binary_folder/kindle-thing"
  case "$(uname -m)" in
    x86_64)        appimage_arch="x86_64";  arch_label="amd64" ;;
    aarch64|arm64) appimage_arch="aarch64"; arch_label="aarch64" ;;
    *)
      echo "Unsupported host architecture: $(uname -m)" >&2
      exit 1
      ;;
  esac
fi

appdir="$PWD/target/KindleThing-${arch_label}.AppDir"
rm -rf "$appdir"
mkdir -p \
  "$appdir/usr/bin" \
  "$appdir/usr/lib" \
  "$appdir/usr/share/applications" \
  "$appdir/usr/share/icons/hicolor/256x256/apps" \
  "$appdir/usr/share/icons/hicolor/512x512/apps" \
  "$appdir/usr/share/metainfo" \
  "$appdir/usr/share/doc/kindle-thing"

cp "$binary_path" "$appdir/usr/bin/kindle-thing"
chmod +x "$appdir/usr/bin/kindle-thing"

# Bundle non-driver keyboard helper libs if dynamically linked, keeping glibc/GPU/Wayland/X11 from host.
if command -v ldd >/dev/null 2>&1; then
  while IFS= read -r lib; do
    if [[ -f "$lib" ]]; then
      cp -L "$lib" "$appdir/usr/lib/"
    fi
  done < <(ldd "$binary_path" | awk '/libxkbcommon/ && $3 ~ /^\// { print $3 }')
fi

cp assets/linux/com.kindlething.KindleThing.desktop "$appdir/com.kindlething.KindleThing.desktop"
cp assets/linux/com.kindlething.KindleThing.desktop "$appdir/usr/share/applications/com.kindlething.KindleThing.desktop"
cp assets/linux/com.kindlething.KindleThing.metainfo.xml "$appdir/usr/share/metainfo/com.kindlething.KindleThing.metainfo.xml"
cp assets/linux/99-kindle-thing.rules "$appdir/usr/share/doc/kindle-thing/99-kindle-thing.rules"

cp assets/AppIcon.iconset/icon_256x256.png "$appdir/com.kindlething.KindleThing.png"
cp assets/AppIcon.iconset/icon_256x256.png "$appdir/usr/share/icons/hicolor/256x256/apps/com.kindlething.KindleThing.png"
cp assets/AppIcon.iconset/icon_512x512.png "$appdir/usr/share/icons/hicolor/512x512/apps/com.kindlething.KindleThing.png"
ln -sf com.kindlething.KindleThing.png "$appdir/.DirIcon"

cat > "$appdir/AppRun" <<'EOF'
#!/bin/sh
set -eu
HERE="$(dirname "$(readlink -f "$0")")"
export LD_LIBRARY_PATH="$HERE/usr/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec "$HERE/usr/bin/kindle-thing" "$@"
EOF
chmod +x "$appdir/AppRun"

if command -v desktop-file-validate >/dev/null 2>&1; then
  desktop-file-validate "$appdir/com.kindlething.KindleThing.desktop"
fi

if [[ -z "$appimagetool_bin" ]]; then
  if command -v appimagetool >/dev/null 2>&1; then
    appimagetool_bin="$(command -v appimagetool)"
  else
    tool_cache="$PWD/target/tools"
    mkdir -p "$tool_cache"
    appimagetool_bin="$tool_cache/appimagetool-${appimage_arch}.AppImage"
    if [[ ! -x "$appimagetool_bin" ]]; then
      curl -fSL \
        "https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-${appimage_arch}.AppImage" \
        -o "$appimagetool_bin"
      chmod +x "$appimagetool_bin"
    fi
  fi
fi

mkdir -p "$PWD/dist"
output_path="$PWD/dist/Kindle-Thing-linux-${arch_label}.AppImage"
rm -f "$output_path"

# Run with APPIMAGE_EXTRACT_AND_RUN=1 so packaging succeeds inside containers/CI without FUSE2.
ARCH="$appimage_arch" APPIMAGE_EXTRACT_AND_RUN=1 "$appimagetool_bin" --no-appstream "$appdir" "$output_path"
chmod +x "$output_path"
echo "$output_path"

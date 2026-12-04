#!/bin/zsh
set -euo pipefail
cd "${0:A:h:h}"

build_profile=release
binary_folder=release
target=""
make_zip=0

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
    --zip)
      make_zip=1
      shift
      ;;
    *)
      echo "Unknown option: $1" >&2
      echo "Usage: $0 [--debug] [--target aarch64-apple-darwin|x86_64-apple-darwin] [--zip]" >&2
      exit 1
      ;;
  esac
done

export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$PWD=. --remap-path-prefix=$HOME=~"

if [[ -n "$target" ]]; then
  cargo build --locked --profile "$build_profile" --target "$target"
  binary_path="target/$target/$binary_folder/kindle-thing"
  case "$target" in
    aarch64-apple-darwin) arch_label="aarch64" ;;
    x86_64-apple-darwin)  arch_label="amd64" ;;
    *)                    arch_label="$target" ;;
  esac
else
  cargo build --locked --profile "$build_profile"
  binary_path="target/$binary_folder/kindle-thing"
  case "$(uname -m)" in
    arm64|aarch64) arch_label="aarch64" ;;
    x86_64)        arch_label="amd64" ;;
    *)             arch_label="$(uname -m)" ;;
  esac
fi

bundle_path="$PWD/dist/Kindle Thing.app"
rm -rf "$bundle_path"
mkdir -p "$bundle_path/Contents/MacOS" "$bundle_path/Contents/Resources"
cp "$binary_path" "$bundle_path/Contents/MacOS/kindle-thing"
cp assets/Info.plist "$bundle_path/Contents/Info.plist"
if ! xcrun actool assets/AppIcon.icon \
  --compile "$bundle_path/Contents/Resources" \
  --platform macosx \
  --minimum-deployment-target 12.0 \
  --app-icon AppIcon \
  --output-partial-info-plist target/icon-info.plist 2>/dev/null; then
  cp assets/AppIcon.icns "$bundle_path/Contents/Resources/AppIcon.icns"
fi
codesign --force --deep --sign - "$bundle_path"
codesign --verify --deep --strict "$bundle_path"
print "$bundle_path"

if [[ "$make_zip" -eq 1 ]]; then
  zip_path="$PWD/dist/Kindle-Thing-macos-${arch_label}.zip"
  rm -f "$zip_path"
  ditto -c -k --sequesterRsrc --keepParent "$bundle_path" "$zip_path"
  print "$zip_path"
fi

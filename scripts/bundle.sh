#!/bin/zsh
set -euo pipefail
cd "${0:A:h:h}"
build_profile=release
binary_folder=release
if [[ "${1:-}" == "--debug" ]]; then
  build_profile=dev
  binary_folder=debug
fi
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$PWD=. --remap-path-prefix=$HOME=~"
cargo build --locked --profile "$build_profile"
bundle_path="$PWD/dist/Kindle Thing.app"
mkdir -p "$bundle_path/Contents/MacOS" "$bundle_path/Contents/Resources"
cp "target/$binary_folder/kindle-thing" "$bundle_path/Contents/MacOS/kindle-thing"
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
print "$bundle_path"

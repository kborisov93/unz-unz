#!/usr/bin/env bash
# Builds the Mac release on a Mac (GitHub Actions runs it for every version tag):
# target/macos-release/unz-unz-<version>-macos.zip and its .sha256; attach both to
# the GitHub release (the app's updater needs the two).
#
# One app for both kinds of Mac (Apple Silicon and Intel: `lipo` joins the two
# builds), with the command-line program inside (unz-unz.app/Contents/MacOS/unz).
# It's signed "ad hoc" (no Apple developer account), so the first start needs
# right-click > Open, or System Settings > Privacy & Security > Open Anyway.
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
out=target/macos-release
app="$out/unz-unz.app"
targets=(aarch64-apple-darwin x86_64-apple-darwin)

# marks this build as the downloadable one, which may replace itself (see unz_core::update)
export UNZ_RELEASE_BUILD=1
export MACOSX_DEPLOYMENT_TARGET=11.0
rustup target add "${targets[@]}"
for target in "${targets[@]}"; do
  cargo build --release --target "$target" -p unz-app -p unz-cli
done

rm -rf "$out"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
for program in unz-unz unz; do
  lipo -create -output "$app/Contents/MacOS/$program" \
    "target/aarch64-apple-darwin/release/$program" "target/x86_64-apple-darwin/release/$program"
done

# the icon, from the app's logo
iconset="$out/unz-unz.iconset"
mkdir -p "$iconset"
for size in 16 32 64 128 256 512; do
  sips -z $size $size crates/unz-app/assets/logo.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
  half=$((size / 2))
  [ $half -ge 16 ] && cp "$iconset/icon_${size}x${size}.png" "$iconset/icon_${half}x${half}@2x.png"
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/unz-unz.icns"
rm -rf "$iconset"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>unz-unz</string>
  <key>CFBundleDisplayName</key><string>unz-unz</string>
  <key>CFBundleIdentifier</key><string>app.unz-unz</string>
  <key>CFBundleExecutable</key><string>unz-unz</string>
  <key>CFBundleIconFile</key><string>unz-unz</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

codesign --force --deep --sign - "$app"
name="unz-unz-$version-macos"
(cd "$out" && ditto -c -k --keepParent unz-unz.app "$name.zip" && shasum -a 256 "$name.zip" > "$name.zip.sha256")
echo "$out/$name.zip"
echo "$out/$name.zip.sha256"

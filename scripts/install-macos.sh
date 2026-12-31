#!/bin/sh
# Build and install the current checkout as a macOS app bundle.
# SIGN_ID: codesigning identity. A stable one avoids new Keychain prompts after rebuilds.
set -eu
cd "$(dirname "$0")/.."
app="${APP_DIR:-/Applications}/Rusty Outlook.app"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cargo build --release --locked
new="$work/Rusty Outlook.app"
mkdir -p "$new/Contents/MacOS" "$new/Contents/Resources" "$work/icon.iconset"
cp "${CARGO_TARGET_DIR:-target}/release/rusty-outlook" "$new/Contents/MacOS/rusty-outlook"
strip -x "$new/Contents/MacOS/rusty-outlook"
for size in 16 32 128 256 512; do
    for scale in 1 2; do
        px=$((size * scale))
        suffix=$([ "$scale" = 2 ] && echo "@2x" || echo "")
        sips -s format png -z "$px" "$px" packaging/rusty-outlook.svg \
            --out "$work/icon.iconset/icon_${size}x${size}${suffix}.png" >/dev/null
    done
done
iconutil -c icns "$work/icon.iconset" -o "$new/Contents/Resources/icon.icns"
cat > "$new/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>Rusty Outlook</string>
<key>CFBundleIdentifier</key><string>io.github.y-ah.rusty-outlook</string>
<key>CFBundleExecutable</key><string>rusty-outlook</string>
<key>CFBundleIconFile</key><string>icon</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>0.1.0</string>
<key>CFBundleVersion</key><string>1</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
codesign --force --sign "${SIGN_ID:--}" "$new"
rm -rf "$app"
ditto "$new" "$app"
echo "Installed $app"

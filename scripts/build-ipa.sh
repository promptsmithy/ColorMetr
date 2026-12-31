#!/bin/sh
# Builds the iPhone app without any signing identity, so nothing personal ends
# up in the result.
#   scripts/build-ipa.sh       dist/ColorMetr-<version>-unsigned.ipa
#   scripts/build-ipa.sh sim   dist/sim/ColorMetr.app for the iOS Simulator
set -eu
cd "$(dirname "$0")/.."
export IPHONEOS_DEPLOYMENT_TARGET=16.0
# Keep the builder's home folder name out of the binary. The encoded form
# (separated by 0x1f) also works when the path contains spaces.
CARGO_ENCODED_RUSTFLAGS=$(printf -- '--remap-path-prefix=%s=/build\037--remap-path-prefix=%s=/src' "$HOME" "$PWD")
export CARGO_ENCODED_RUSTFLAGS
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

if [ "${1:-}" = sim ]; then
	target=aarch64-apple-ios-sim platform=iPhoneSimulator out=dist/sim
else
	target=aarch64-apple-ios platform=iPhoneOS out=dist/ios/Payload
fi
cargo build --release --target "$target" -p colormetr-ios

app="$out/ColorMetr.app"
rm -rf "$app"
mkdir -p "$app"
cp "target/$target/release/ColorMetr-iOS" "$app/ColorMetr"
sed -e "s/@VERSION@/$version/" -e "s/@PLATFORM@/$platform/" packaging/Info.plist >"$app/Info.plist"
plutil -convert binary1 "$app/Info.plist"
printf 'APPL????' >"$app/PkgInfo"
sips -z 120 120 assets/icon.png --out "$app/AppIcon60x60@2x.png" >/dev/null
sips -z 180 180 assets/icon.png --out "$app/AppIcon60x60@3x.png" >/dev/null

if [ "${1:-}" = sim ]; then
	codesign --force --sign - "$app"
	echo "$app"
else
	ipa="dist/ColorMetr-$version-unsigned.ipa"
	rm -f "$ipa"
	(cd dist/ios && zip -qry "../../$ipa" Payload)
	echo "$ipa"
fi

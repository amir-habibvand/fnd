#!/bin/sh
# Builds Fnd.app into the given folder (default: dist).
set -eu
cd "$(dirname "$0")/.."
out="${1:-dist}"
app="$out/Fnd.app/Contents"
export MACOSX_DEPLOYMENT_TARGET=14.0
cargo build --release --locked --bin fnd
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
rm -rf "$out/Fnd.app"
mkdir -p "$app/MacOS" "$app/Resources"
cp "${CARGO_TARGET_DIR:-target}/release/fnd" "$app/MacOS/Fnd"
cp packaging/Fnd.icns "$app/Resources/"
cp -R skills "$app/Resources/"
sed "s/@VERSION@/$version/g" packaging/Info.plist > "$app/Info.plist"
# "-" signs without a certificate. Set SIGN_IDENTITY to use a real one.
codesign --force --sign "${SIGN_IDENTITY:--}" "$out/Fnd.app"
echo "Built $out/Fnd.app"

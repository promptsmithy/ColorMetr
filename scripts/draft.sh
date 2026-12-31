#!/bin/sh
# Builds both apps and the Windows tests, puts them in a draft release and has
# GitHub's Windows machine check it. Usage: scripts/draft.sh NOTES-FILE
# Afterwards, publish exactly what was tested with scripts/publish.sh.
set -eu
cd "$(dirname "$0")/.."
notes=$1
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
scripts/build-exe.sh &
exe=$!
scripts/build-ipa.sh
wait "$exe"
CARGO_ENCODED_RUSTFLAGS=$(printf -- '--remap-path-prefix=%s=/build\037--remap-path-prefix=%s=/src' "$HOME" "$PWD")
export CARGO_ENCODED_RUSTFLAGS
rm -rf target/windows-tests && mkdir -p target/windows-tests
CARGO_TARGET_DIR=target/win cargo test --no-run --release --target x86_64-pc-windows-gnu \
    -p colormetr-core -p colormetr-desktop 2>&1 | sed -n 's/.*(\(target.*\.exe\)).*/\1/p' |
    while read -r f; do cp "$f" target/windows-tests/; done
(cd target/windows-tests && zip -q ../../dist/windows-tests.zip -FS ./*.exe)
(cd dist && shasum -a 256 "ColorMetr-$version-x64.exe" "ColorMetr-$version-unsigned.ipa" >SHA256SUMS.txt)
set -- "dist/ColorMetr-$version-x64.exe" "dist/ColorMetr-$version-unsigned.ipa" dist/SHA256SUMS.txt dist/windows-tests.zip
case $(gh release view "v$version" --json isDraft --jq .isDraft 2>/dev/null) in
    false) echo "v$version is already published."; exit 1 ;;
    true) # The check failed before, so try again with new files.
        gh release upload "v$version" "$@" --clobber
        gh release edit "v$version" --notes-file "$notes" ;;
    *) gh release create "v$version" "$@" --draft --title "ColorMetr $version" --notes-file "$notes" ;;
esac
gh workflow run windows-check.yml -f "tag=v$version"

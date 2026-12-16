#!/usr/bin/env bash
# Build a release tarball of Spotter: dist/spotter-<os>-<arch>.tar.gz (+ .sha256).
#
#   scripts/package.sh             build the tarball
#   scripts/package.sh --publish   ...and publish it as GitHub release v<version> (needs `gh`)
#
# The tarball holds the binaries (spotter = app + daemon, spot, spotter-native-host), the
# icon, desktop entry, systemd unit, the browser extension and install.sh. To install it:
#   tar xzf spotter-linux-x86_64.tar.gz && spotter-linux-x86_64/install.sh
set -euo pipefail

cd "$(dirname "$0")/.."
publish=false
case "${1:-}" in
    --publish) publish=true ;;
    "") ;;
    *) echo "usage: $0 [--publish]" >&2; exit 2 ;;
esac

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
os=$(uname -s | tr '[:upper:]' '[:lower:]')
arch=$(uname -m)
name="spotter-$os-$arch"
stage="dist/$name"

echo "==> building spotter $version ($os/$arch)"
# Not --locked: a version bump in Cargo.toml has to reach Cargo.lock. --publish below
# refuses to run until that's committed.
cargo build --release -p spotter-ui -p spot -p spotter-native-host

rm -rf "$stage" "dist/$name.tar.gz" "dist/$name.tar.gz.sha256"
mkdir -p "$stage/bin" "$stage/share"
for bin in spotter spot spotter-native-host; do
    install -m 755 "target/release/$bin" "$stage/bin/"
done
install -m 644 assets/spotter.svg contrib/spotter.desktop contrib/spotter.service "$stage/share/"
cp -r extension "$stage/extension"
rm -rf "$stage/extension/test"
install -m 755 scripts/install.sh "$stage/install.sh"
cp README.md "$stage/"
echo "$version" > "$stage/VERSION"

tar -C dist -czf "dist/$name.tar.gz" "$name"
(cd dist && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
echo "==> dist/$name.tar.gz ($(du -h "dist/$name.tar.gz" | cut -f1))"

if $publish; then
    tag="v$version"
    if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
        echo "uncommitted changes; commit before publishing" >&2
        exit 1
    fi
    # The release is tagged at HEAD, so GitHub must have it (else it answers HTTP 500).
    git fetch -q origin
    if [ -z "$(git branch -r --contains HEAD)" ]; then
        echo "HEAD isn't on GitHub yet; git push first" >&2
        exit 1
    fi
    if gh release view "$tag" >/dev/null 2>&1; then
        echo "==> uploading to existing release $tag"
        gh release upload "$tag" "dist/$name.tar.gz" "dist/$name.tar.gz.sha256" --clobber
    else
        echo "==> creating release $tag"
        gh release create "$tag" "dist/$name.tar.gz" "dist/$name.tar.gz.sha256" \
            --title "Spotter $version" --generate-notes --target "$(git rev-parse HEAD)"
    fi
fi

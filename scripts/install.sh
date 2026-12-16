#!/usr/bin/env bash
# Install Spotter for this user (no root): binaries in ~/.local/bin, the daemon started at
# every login (systemd user unit on Linux, a LaunchAgent on macOS), the app in the launcher,
# and the browser extension's native host registered.
#
#   ./install.sh                  from an unpacked release tarball: install it
#   scripts/install.sh            from anywhere else: download the latest release, install it
#   scripts/install.sh --version v0.1.0     a given release
#   scripts/install.sh --uninstall          remove it all (your data and config stay)
#
# Data, config and logs are untouched: ~/.local/share/spotter, ~/.config/spotter,
# ~/.local/state/spotter.
set -euo pipefail

REPO=madebyaman/spotter
BIN="$HOME/.local/bin"
SHARE="${XDG_DATA_HOME:-$HOME/.local/share}"
UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
AGENT="$HOME/Library/LaunchAgents/com.github.madebyaman.spotter.plist"
BINARIES=(spotter spot spotter-native-host)

os=$(uname -s)
here=$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)

say() { printf '==> %s\n' "$*"; }

stop_daemon() {
    if [ "$os" = Linux ]; then
        # spotterd.service: the unit from before the daemon moved into `spotter`.
        for unit in spotter.service spotterd.service; do
            systemctl --user disable --now "$unit" >/dev/null 2>&1 || true
        done
        rm -f "$UNIT_DIR/spotterd.service"
    else
        launchctl bootout "gui/$(id -u)" "$AGENT" >/dev/null 2>&1 || true
    fi
    pkill -x spotterd >/dev/null 2>&1 || true
    pkill -f "^$BIN/spotter daemon" >/dev/null 2>&1 || true
}

uninstall() {
    say "stopping the daemon"
    stop_daemon
    [ -x "$BIN/spotter-native-host" ] && "$BIN/spotter-native-host" uninstall || true
    for b in "${BINARIES[@]}"; do rm -f "$BIN/$b"; done
    rm -rf "$SHARE/spotter/extension"
    if [ "$os" = Linux ]; then
        rm -f "$UNIT_DIR/spotter.service" "$SHARE/applications/spotter.desktop" \
            "$SHARE/icons/hicolor/scalable/apps/spotter.svg"
        systemctl --user daemon-reload || true
    else
        rm -f "$AGENT"
    fi
    say "uninstalled (data and config kept in ~/.local/share/spotter and ~/.config/spotter)"
}

# Download a release into a temp dir and run its install.sh.
fetch_and_install() {
    local tag=$1 arch name url
    arch=$(uname -m)
    case "$os" in Linux) name="spotter-linux-$arch" ;; Darwin) name="spotter-darwin-$arch" ;;
        *) echo "unsupported OS: $os" >&2; exit 1 ;; esac
    # Global, not local: the EXIT trap runs after this function has returned.
    tmp=$(mktemp -d)
    trap 'rm -rf "${tmp:-}"' EXIT
    say "downloading $name (${tag:-latest})"
    if command -v gh >/dev/null 2>&1 && gh auth status >/dev/null 2>&1; then
        gh release download ${tag:+"$tag"} --repo "$REPO" --dir "$tmp" \
            --pattern "$name.tar.gz" --pattern "$name.tar.gz.sha256" \
            || { echo "no $name in release ${tag:-latest} of $REPO (published yet?)" >&2; exit 1; }
    else
        if [ -n "$tag" ]; then url="https://github.com/$REPO/releases/download/$tag"
        else url="https://github.com/$REPO/releases/latest/download"; fi
        curl -fsSL -o "$tmp/$name.tar.gz" "$url/$name.tar.gz"
        curl -fsSL -o "$tmp/$name.tar.gz.sha256" "$url/$name.tar.gz.sha256"
    fi
    (cd "$tmp" && if command -v sha256sum >/dev/null; then sha256sum -c --quiet "$name.tar.gz.sha256";
        else shasum -a 256 -c --quiet "$name.tar.gz.sha256"; fi)
    tar -C "$tmp" -xzf "$tmp/$name.tar.gz"
    bash "$tmp/$name/install.sh"
}

install_here() {
    say "installing Spotter $(cat "$here/VERSION" 2>/dev/null || echo '?') to $BIN"
    stop_daemon
    mkdir -p "$BIN" "$SHARE/spotter"
    for b in "${BINARIES[@]}"; do install -m 755 "$here/bin/$b" "$BIN/$b"; done

    # The extension, for chrome://extensions → Load unpacked. Its ID is pinned by its key,
    # so the native host accepts it wherever it's loaded from.
    rm -rf "$SHARE/spotter/extension"
    cp -r "$here/extension" "$SHARE/spotter/extension"
    "$BIN/spotter-native-host" install >/dev/null

    if [ "$os" = Linux ]; then
        install -Dm 644 "$here/share/spotter.svg" "$SHARE/icons/hicolor/scalable/apps/spotter.svg"
        # Absolute paths: launchers (rofi, ...) get the session's PATH, which often lacks ~/.local/bin.
        mkdir -p "$SHARE/applications"
        sed "s|^Exec=spotter|Exec=$BIN/spotter|" "$here/share/spotter.desktop" > "$SHARE/applications/spotter.desktop"
        command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -qtf "$SHARE/icons/hicolor" || true
        command -v update-desktop-database >/dev/null && update-desktop-database -q "$SHARE/applications" || true

        install -Dm 644 "$here/share/spotter.service" "$UNIT_DIR/spotter.service"
        systemctl --user daemon-reload
        systemctl --user enable --now spotter.service
        say "daemon running and enabled at login (systemctl --user status spotter)"
    else
        mkdir -p "$(dirname "$AGENT")"
        cat > "$AGENT" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>com.github.madebyaman.spotter</string>
    <key>ProgramArguments</key><array><string>$BIN/spotter</string><string>daemon</string></array>
    <key>RunAtLoad</key><true/>
    <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict>
</plist>
PLIST
        launchctl bootstrap "gui/$(id -u)" "$AGENT"
        say "daemon running and started at login (LaunchAgent $(basename "$AGENT"))"
    fi

    # An older `cargo install` earlier on PATH would shadow these.
    for b in "${BINARIES[@]}" spotterd spotter-ui; do
        found=$(command -v "$b" 2>/dev/null || true)
        if [ -n "$found" ] && [ "$found" != "$BIN/$b" ]; then
            echo "warning: $found shadows or predates this install; remove it: rm $found" >&2
        fi
    done
    case ":$PATH:" in *":$BIN:"*) ;; *) echo "warning: $BIN isn't on your PATH" >&2 ;; esac

    say "done. Open Spotter from the launcher or run \`spotter\`; \`spot\` is the CLI."
    say "browser extension: chrome://extensions → Developer mode → Load unpacked → $SHARE/spotter/extension"
}

case "${1:-}" in
    --uninstall) uninstall ;;
    --version) fetch_and_install "${2:?--version needs a tag, e.g. v0.1.0}" ;;
    "") if [ -x "$here/bin/spotter" ]; then install_here; else fetch_and_install ""; fi ;;
    *) echo "usage: $0 [--version TAG | --uninstall]" >&2; exit 2 ;;
esac

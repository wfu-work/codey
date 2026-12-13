#!/bin/sh
# Install Codey for a server (no windows): `codey serve`, `codey login`,
# `codey update`, the thread commands and `codey mcp`.
#
#   curl -fsSL https://<your-codey-server>/dl/install.sh | CODEY_SITE_URL=https://<your-codey-server> sh
#   curl -fsSL https://<your-codey-server>/dl/install.sh | CODEY_SITE_URL=https://<your-codey-server> sh -s -- --login
#
# CODEY_CDN / CODEY_SITE_URL: release host base URL (required).
# CODEY_INSTALL_DIR: where `codey` goes (default ~/.local/bin).
# CODEY_VERSION: a version to install instead of the latest.
set -eu

CDN=${CODEY_CDN:-${CODEY_SITE_URL:-}}
CDN=${CDN%/}
DIR=${CODEY_INSTALL_DIR:-$HOME/.local/bin}

fail() { echo "codey: $*" >&2; exit 1; }
[ -n "$CDN" ] || fail "CODEY_CDN or CODEY_SITE_URL is required"

mode=""
if [ "$#" -gt 0 ]; then
    [ "$#" -eq 1 ] && { [ "$1" = --login ] || [ "$1" = --connect ]; } || fail "usage: sh install.sh [--login]"
    mode=$1
fi

case $(uname -s) in
    Linux) os=linux ;;
    Darwin) os=macos ;;
    *) fail "this system ($(uname -s)) is not supported; on Windows, install the app" ;;
esac
case $(uname -m) in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) fail "this processor ($(uname -m)) is not supported" ;;
esac
target="$os-$arch"

command -v curl >/dev/null || fail "curl is needed"
# Each line of latest.txt: `version <v>`, or `<target> <url> <sha256>`.
if [ -n "${CODEY_VERSION:-}" ]; then
    version=$CODEY_VERSION
    name="codey-server_${version}_${os}_${arch}.tar.gz"
    url="$CDN/releases/$version/$name"
    sha=$(curl -fsSL "$url.sha256" | cut -d' ' -f1) || fail "no Codey $version for $target"
else
    index=$(curl -fsSL -H 'Cache-Control: no-cache' "$CDN/releases/server/latest.txt") || fail "cannot reach $CDN"
    version=$(printf '%s\n' "$index" | awk '$1 == "version" { print $2 }')
    line=$(printf '%s\n' "$index" | awk -v t="$target" '$1 == t { print $2, $3 }')
    [ -n "$line" ] || fail "no Codey for $target yet"
    url=${line% *}
    sha=${line#* }
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
echo "Downloading Codey ${version} for ${target}…"
curl -fsSL "$url" -o "$tmp/codey.tar.gz" || fail "download failed: $url"

if command -v sha256sum >/dev/null; then
    got=$(sha256sum "$tmp/codey.tar.gz" | cut -d' ' -f1)
else
    got=$(shasum -a 256 "$tmp/codey.tar.gz" | cut -d' ' -f1)
fi
[ "$got" = "$sha" ] || fail "the download is damaged (SHA-256 $got, expected $sha)"

tar -xzf "$tmp/codey.tar.gz" -C "$tmp" codey
mkdir -p "$DIR"
# Rename on the same file system so a running service retains its executable.
bin="$DIR/codey"
updated=false
if [ ! -x "$bin" ] || ! cmp -s "$tmp/codey" "$bin"; then
    stage=$(mktemp "$DIR/.codey.XXXXXX")
    trap 'rm -rf "$tmp"; rm -f "$stage"' EXIT
    cp "$tmp/codey" "$stage"
    chmod 755 "$stage"
    [ "$("$stage" --version </dev/null)" = "codey $version" ] || fail "the package does not contain Codey $version for $target"
    mv -f "$stage" "$bin"
    updated=true
fi
if tar -xzf "$tmp/codey.tar.gz" -C "$tmp" imc 2>/dev/null && [ -f "$tmp/imc" ]; then
    imc_bin="$DIR/imc"
    if [ ! -x "$imc_bin" ] || ! cmp -s "$tmp/imc" "$imc_bin"; then
        imc_stage=$(mktemp "$DIR/.imc.XXXXXX")
        cp "$tmp/imc" "$imc_stage"
        chmod 755 "$imc_stage"
        mv -f "$imc_stage" "$imc_bin"
    fi
fi
echo "Installed $bin ($version)"

case ":$PATH:" in
    *":$DIR:"*) ;;
    *) echo "Add $DIR to your PATH, e.g.: echo 'export PATH=\"$DIR:\$PATH\"' >> ~/.profile" ;;
esac

# Minimal Linux hosts may have no user service manager. Distinguish that
# case from permission or unit errors, which service install must report.
no_user_systemd() {
    [ "$os" = linux ] || return 1
    command -v systemctl >/dev/null && [ -d /run/systemd/system ] || return 0
    error=$(LC_ALL=C systemctl --user show-environment </dev/null 2>&1 >/dev/null) && return 1
    case "$error" in
        "Failed to connect to "*"No medium found"|"Failed to connect to "*"No such file or directory"|*"\$DBUS_SESSION_BUS_ADDRESS and \$XDG_RUNTIME_DIR not defined"*) return 0 ;;
    esac
    return 1
}

restart_if_running() {
    "$updated" || return 0
    "$bin" service probe </dev/null >/dev/null 2>&1 || return 0
    if [ "$os" = linux ] && ! no_user_systemd && systemctl --user is-active --quiet codey </dev/null 2>/dev/null; then
        systemctl --user restart codey </dev/null
        echo "Restarted Codey service ($version)"
    elif [ "$os" = macos ] && launchctl print "gui/$(id -u)/ai.codey.serve" </dev/null >/dev/null 2>&1; then
        launchctl kickstart -k "gui/$(id -u)/ai.codey.serve" </dev/null
        echo "Restarted Codey service ($version)"
    else
        "$bin" service stop </dev/null >/dev/null 2>&1 || true
        data=${CODEY_HOME:-$HOME/.codey}
        (umask 077; mkdir -p "$data"; nohup "$bin" serve </dev/null >>"$data/serve.log" 2>&1 &)
        echo "Restarted Codey service ($version)"
    fi
}

restart_if_running

ensure_service_running() {
    if no_user_systemd; then
        echo "User systemd is unavailable. Codey will run in the background for this boot. Run this installer again after a reboot, or enable a user service manager." >&2
        if ! "$bin" service probe </dev/null >/dev/null 2>&1; then
            data=${CODEY_HOME:-$HOME/.codey}
            (umask 077; mkdir -p "$data"; nohup "$bin" serve </dev/null >>"$data/serve.log" 2>&1 &)
        fi
    else
        "$bin" service install </dev/null
    fi
    attempts=0
    until "$bin" service probe </dev/null >/dev/null 2>&1; do
        attempts=$((attempts + 1))
        [ "$attempts" -lt 60 ] || fail "the Codey service did not become ready; check its logs and retry"
        sleep 1
    done
}

if [ "$mode" = --login ]; then
    ensure_service_running
    "$bin" login
    exit 0
fi

if [ "$mode" = --connect ]; then
    ensure_service_running
    "$bin" service enroll >/dev/null || fail "could not connect this server; check the error above and retry"
    echo "Connected. This server will appear in Settings → Devices in Codey."
    exit 0
fi

cat <<EOF

Next:
  codey service install          keep Codey running here, also after a reboot
  codey login                    sign in to your Codey server account
  codey update                   update Codey to the latest release
  codey threads                  the threads here; \`codey --help\` for more

Coding agents (Claude Code, Codex, …) run as this user: install and sign in to them here.
EOF

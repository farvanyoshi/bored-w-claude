#!/bin/sh
# Install cellsurf from its GitHub releases (docs/install.md).
#
#   CELLSURF_VERSION      release tag to install, e.g. v0.2.0 (default: latest)
#   CELLSURF_INSTALL_DIR  where the program goes (default: ~/.local/bin)
#   CELLSURF_BASE_URL     take the files from here instead (tests, mirrors)
#
#   --with-chromium       also download the Chromium engine (105 to 320 MB)
#   --without-chromium    don't, and don't ask
# Without either, it asks; with nobody to ask, Chromium is left out.
set -eu

REPO=farvanyoshi/bored-w-claude

die() { echo "cellsurf install: $*" >&2; exit 1; }

# fetch FILE: download one release file into $tmp
fetch() {
    if [ -n "${CELLSURF_BASE_URL:-}" ]; then
        curl -fsSL "$CELLSURF_BASE_URL/$1" -o "$tmp/$1" || die "cannot download $1"
        return
    fi
    if [ -n "${CELLSURF_VERSION:-}" ]; then
        url=https://github.com/$REPO/releases/download/$CELLSURF_VERSION/$1
    else
        url=https://github.com/$REPO/releases/latest/download/$1
    fi
    curl -fsSL --proto '=https' "$url" -o "$tmp/$1" 2>/dev/null && return
    # a private repository answers only signed-in users
    command -v gh >/dev/null 2>&1 &&
        gh release download ${CELLSURF_VERSION:+"$CELLSURF_VERSION"} -R "$REPO" -p "$1" -O "$tmp/$1" --clobber &&
        return
    die "cannot download $url (for a private repository, install gh and run: gh auth login)"
}

main() {
    chromium=
    for arg in "$@"; do
        case $arg in
            --with-chromium) chromium=yes ;;
            --without-chromium) chromium=no ;;
            *) die "unknown option $arg (--with-chromium or --without-chromium)" ;;
        esac
    done

    case "$(uname -s) $(uname -m)" in
        "Linux x86_64") target=x86_64-unknown-linux-gnu ;;
        "Linux aarch64" | "Linux arm64") target=aarch64-unknown-linux-gnu ;;
        "Darwin x86_64")
            # a shell under Rosetta reports x86_64 on Apple silicon
            if [ "$(sysctl -n sysctl.proc_translated 2>/dev/null)" = 1 ]; then
                target=aarch64-apple-darwin
            else
                target=x86_64-apple-darwin
            fi ;;
        "Darwin arm64") target=aarch64-apple-darwin ;;
        *) die "no build for $(uname -s) $(uname -m); build from source: https://github.com/$REPO" ;;
    esac
    command -v curl >/dev/null 2>&1 || die "curl is needed"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256="sha256sum"
    elif command -v shasum >/dev/null 2>&1; then
        sha256="shasum -a 256"
    else
        die "sha256sum or shasum is needed to verify the download"
    fi

    dir=${CELLSURF_INSTALL_DIR:-$HOME/.local/bin}
    archive=cellsurf-$target.tar.gz
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 1' HUP INT TERM

    fetch "$archive"
    fetch SHA256SUMS
    want=$(awk -v f="$archive" '$2 == f { print $1 }' "$tmp/SHA256SUMS")
    [ -n "$want" ] || die "SHA256SUMS has no entry for $archive"
    got=$($sha256 "$tmp/$archive" | awk '{ print $1 }')
    [ "$got" = "$want" ] || die "checksum mismatch for $archive: nothing was installed"

    tar -xzf "$tmp/$archive" -C "$tmp" cellsurf/cellsurf
    mkdir -p "$dir"
    # copy, then rename: an upgrade never leaves a half-written program
    cp "$tmp/cellsurf/cellsurf" "$dir/.cellsurf.new"
    chmod 755 "$dir/.cellsurf.new"
    mv -f "$dir/.cellsurf.new" "$dir/cellsurf"

    "$dir/cellsurf" --version || die "$dir/cellsurf does not run on this system"
    echo "installed $dir/cellsurf"
    case ":$PATH:" in
        *":$dir:"*) ;;
        *) echo "add it to your PATH: export PATH=\"$dir:\$PATH\"" ;;
    esac

    if [ -z "$chromium" ]; then
        have=${CELLSURF_CHROMIUM:-${CELLSURF_HOME:-$HOME/.cellsurf}/chromium}
        if [ -n "$(ls "$have" 2>/dev/null)" ]; then
            chromium=yes # chosen before: keep it up to date
        elif (: < /dev/tty) 2>/dev/null; then
            # standard input is this script under `curl | sh`
            printf 'Also download the Chromium engine (105 to 320 MB)? [y/N] ' > /dev/tty
            answer=
            read -r answer < /dev/tty || true
            case $answer in [yY] | [yY][eE][sS]) chromium=yes ;; esac
        fi
    fi
    if [ "$chromium" = yes ]; then
        "$dir/cellsurf" --install-chromium < /dev/null ||
            die "cellsurf is installed, but Chromium is not; to try again: $dir/cellsurf --install-chromium"
    else
        echo "without Chromium; to add it later: $dir/cellsurf --install-chromium"
    fi
}

# the whole script is read before anything runs, so a cut-off download does nothing
main "$@"

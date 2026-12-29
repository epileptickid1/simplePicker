#!/bin/sh
# Installs simplePicker for this user, without root:
#   curl -fsSL https://github.com/epileptickid1/simplePicker/releases/latest/download/install.sh | sh
set -eu

from=${SPICK_RELEASES:-https://github.com/epileptickid1/simplePicker/releases/latest/download}
dir=$HOME/.local/bin

fail() {
    echo "$1" >&2
    exit 1
}

get() {
    if command -v curl >/dev/null; then
        curl -fsSL -o "$new/$1" "$from/$1"
    else
        wget -q -O "$new/$1" "$from/$1"
    fi || fail "cannot download $from/$1"
}

check_sum() {
    if command -v sha256sum >/dev/null; then
        (cd "$new" && grep " \*\{0,1\}$1$" SHA256SUMS | sha256sum -c - >/dev/null 2>&1)
    else
        (cd "$new" && grep " \*\{0,1\}$1$" SHA256SUMS | shasum -a 256 -c - >/dev/null 2>&1)
    fi
}

# A function, so that nothing is done if only a part of this file has arrived.
main() {
    case "$(uname -s) $(uname -m)" in
    "Linux x86_64") asset=spick ;;
    "Linux aarch64"|"Linux arm64") asset=spick-linux-aarch64 ;;
    "Darwin arm64") asset=spick-macos-aarch64 ;;
    "Darwin x86_64") asset=spick-macos-x86_64 ;;
    *) fail "simplePicker does not have a build for $(uname -s) $(uname -m)." ;;
    esac
    there=$(command -v spick || true)
    [ -n "$there" ] || [ ! -e "$dir/spick" ] || there=$dir/spick
    if [ -n "$there" ]; then
        echo "simplePicker is installed already: $there"
        echo "It updates itself. To do it at once: spick update"
        return
    fi

    mkdir -p "$dir"
    new=$(mktemp -d "$dir/.spick-XXXXXX")
    trap 'rm -rf "$new"' EXIT
    trap 'exit 1' HUP INT TERM
    get SHA256SUMS
    get "$asset"
    check_sum "$asset" ||
        fail "The checksum is wrong, nothing was installed. Please try again."
    chmod +x "$new/$asset"
    version=$("$new/$asset" --version) || fail "simplePicker does not run here, nothing was installed."
    mv "$new/$asset" "$dir/spick"
    echo "$version is installed: $dir/spick"
    case ":$PATH:" in
    *":$dir:"*) echo "Run it in any folder: spick" ;;
    *)
        echo "This folder is not in your PATH yet. Add it and open a new terminal:"
        echo "  fish:       fish_add_path ~/.local/bin"
        echo "  bash, zsh:  echo 'export PATH=\"\$HOME/.local/bin:\$PATH\"' >> ~/.\$(basename \"\$SHELL\")rc"
        ;;
    esac
}

main

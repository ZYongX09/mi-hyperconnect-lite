#!/usr/bin/env bash
set -euo pipefail
umask 077

if (( $# != 1 )) || [[ -z $1 || $1 == */ ]]; then
    printf 'Usage: %s OUTPUT_FILE\n' "$0" >&2
    exit 2
fi
out=$1
[[ $out == /* ]] || out=$PWD/$out
if [[ -e $out || -L $out ]]; then
    printf 'Refusing to replace an existing output.\n' >&2
    exit 1
fi

src=$(dirname -- "${BASH_SOURCE[0]}")/desktop-player.c
packages=(libavformat libavcodec libavutil libswscale sdl2)
cflags=$(pkg-config --cflags "${packages[@]}")
libs=$(pkg-config --libs "${packages[@]}")
read -r -a compile_flags <<< "$cflags"
read -r -a link_flags <<< "$libs"

# Compile privately on the destination filesystem. Publishing with link(2)
# also refuses a file, directory or symlink created during compilation.
tmp=$(mktemp -d -- "${out%/*}/.desktop-player.XXXXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
TMPDIR=$tmp "${CC:-cc}" -std=c11 -O2 -fstack-protector-strong -fPIE -pie \
    -Wall -Wextra -Wpedantic -Werror -Wformat=2 -Wshadow -Wconversion -Wstrict-prototypes \
    "${compile_flags[@]}" "$src" -Wl,-z,relro,-z,now "${link_flags[@]}" -o "$tmp/player"
chmod 700 "$tmp/player"
ln -T -- "$tmp/player" "$out"

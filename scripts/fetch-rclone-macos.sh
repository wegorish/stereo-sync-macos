#!/bin/sh
set -eu

version=v1.76.0
archive="rclone-${version}-osx-arm64.zip"
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
destination="$script_dir/../src-tauri/binaries"
temporary=$(mktemp -d)
trap 'rm -rf "$temporary"' EXIT

curl --fail --silent --show-error --location \
    "https://downloads.rclone.org/$version/$archive" -o "$temporary/$archive"
curl --fail --silent --show-error --location \
    "https://raw.githubusercontent.com/rclone/rclone/$version/COPYING" -o "$temporary/rclone-LICENSE.txt"

(
    cd "$temporary"
    printf '%s  %s\n' \
        e72dc90b70f4947a7b72b61bde4a4fbba5777b2874fb448951ffdde67ebd0ab7 "$archive" \
        8cd2e9e750b90a04b7d82dbbca3930c696ae0309d7c10464f90a44f45754cd04 rclone-LICENSE.txt |
        shasum -a 256 -c -
    unzip -q "$archive" "rclone-${version}-osx-arm64/rclone"
)

mkdir -p "$destination"
install -m 755 "$temporary/rclone-${version}-osx-arm64/rclone" "$destination/rclone"
install -m 644 "$temporary/rclone-LICENSE.txt" "$destination/rclone-LICENSE.txt"

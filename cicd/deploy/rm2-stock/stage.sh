#!/bin/sh
# Stage the normal pipeline artifact for the RM2 stock Reader preview signer.
set -eu

if [ "$#" -ne 2 ]; then
    echo "usage: sh stage.sh CI_ARTIFACT_DIRECTORY NEW_PAYLOAD_DIRECTORY" >&2
    exit 2
fi
artifact=$(realpath -- "$1")
payload=$(realpath -m -- "$2")
if [ -e "$payload" ] || [ -L "$payload" ]; then
    echo "payload directory already exists" >&2
    exit 1
fi

repo=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
revision=$(git -C "$repo" rev-parse HEAD)
tag=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["tag"])' "$artifact/provenance.json")
python3 "$repo/cicd/release/build.py" verify --tag "$tag" --sha "$revision" --output "$artifact"

stage=$(mktemp -d -- "$(dirname "$payload")/.stock-reader.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
trap 'exit 1' HUP INT TERM
umask 022
bin=home/root/.local/lib/remarkable-buddies/reader-buddy
unit=usr/lib/systemd/system/reader-buddy.service
share=usr/share/remarkable-buddies
mkdir -p "$stage/${bin%/*}" "$stage/${unit%/*}" "$stage/$share"
tar -xzOf "$artifact/reader-buddy-armv7-unknown-linux-gnueabihf.tar.gz" reader-buddy > "$stage/$bin"
test -s "$stage/$bin"
chmod 755 "$stage/$bin"
git -C "$repo" show "$revision:cicd/deploy/rm2-stock/reader-buddy.service" > "$stage/$unit"
git -C "$repo" show "$revision:LICENSE" > "$stage/$share/LICENSE"
install -m 644 "$artifact/provenance.json" "$stage/$share/provenance.json"
chmod 755 "$stage"
mv -T -- "$stage" "$payload"

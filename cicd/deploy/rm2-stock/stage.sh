#!/bin/sh
# Stage the normal pipeline artifact for the selected RM2 Reader preview.
set -eu

case "$#:${3:-}" in
    2:|4:--qt-editor-bundle) ;;
    *)
        echo "usage: sh stage.sh CI_ARTIFACT_DIRECTORY NEW_PAYLOAD_DIRECTORY [--qt-editor-bundle SDK_BUNDLE]" >&2
        exit 2
        ;;
esac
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
root="$stage/root"
archive="$artifact/reader-buddy-armv7-unknown-linux-gnueabihf.tar.gz"
if [ "$#" -eq 4 ]; then
    git -C "$repo" diff --quiet "$revision" -- cicd/deploy/rm2-resident || {
        echo "resident packaging inputs differ from the candidate revision" >&2
        exit 1
    }
    tar -xzOf "$archive" reader-buddy > "$stage/reader-buddy"
    app_sha=$(sha256sum "$stage/reader-buddy" | cut -d' ' -f1)
    python3 -B "$repo/cicd/deploy/rm2-resident/build_payload.py" \
        --app "$stage/reader-buddy" --app-sha256 "$app_sha" --qt-editor-preview \
        --bundle "$4" --output "$stage/resident"
    root="$stage/resident/root"
else
    mkdir -p "$root/${bin%/*}" "$root/${unit%/*}"
    tar -xzOf "$archive" reader-buddy > "$root/$bin"
    test -s "$root/$bin"
    chmod 755 "$root/$bin"
    git -C "$repo" show "$revision:cicd/deploy/rm2-stock/reader-buddy.service" > "$root/$unit"
fi
mkdir -p "$root/$share"
git -C "$repo" show "$revision:LICENSE" > "$root/$share/LICENSE"
install -m 644 "$artifact/provenance.json" "$root/$share/provenance.json"
chmod 755 "$root"
mv -T -- "$root" "$payload"

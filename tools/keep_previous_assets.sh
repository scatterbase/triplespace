#!/usr/bin/env bash
# Keeps the built frontend as "the release before's" (ADR 0057 §9): copies ui/dist to
# ui/dist-previous, which the binaries embed beside ui/dist, so that a page drawn by the
# release before still finds its hashed stylesheet and script during a rolling deploy.
#
# Run it when cutting a release, with the previous release's build still in ui/dist and
# before `npm run build` replaces it:
#
#   tools/keep_previous_assets.sh            # from ui/dist
#   tools/keep_previous_assets.sh path/dist  # from another build's dist directory
#
# A deployment that sets `web.assets_from` needs none of this: its base keeps every
# release's files.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
FROM=${1:-"$ROOT/ui/dist"}
TO="$ROOT/ui/dist-previous"

[ -f "$FROM/manifest.json" ] || { echo "no build at $FROM (no manifest.json)" >&2; exit 1; }
rm -rf "$TO"
mkdir -p "$TO"
cp -R "$FROM/." "$TO/"
# Its lists are its own: only the hashed files are served from here.
rm -f "$TO/manifest.json" "$TO/packages.json"
echo "kept $(find "$TO" -type f | wc -l | tr -d ' ') files of the build at $FROM in $TO" >&2

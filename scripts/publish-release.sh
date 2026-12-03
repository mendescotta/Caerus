#!/bin/sh
# Publish a verified draft after uploading every asset. Run in the release job
# with GH_TOKEN, an annotated tag, its notes file, and the staged asset directory.
# Usage: scripts/publish-release.sh TAG NOTES_FILE DIST_DIRECTORY
set -eu

tag=${1:?Specify the release tag}
notes=${2:?Specify the notes file}
dist=${3:?Specify the release asset directory}
grep -q '[^[:space:]]' "$notes" || {
    echo "The annotated $tag tag needs a release notes body" >&2
    exit 1
}

if draft=$(gh release view "$tag" --json isDraft --jq .isDraft); then
    if [ "$draft" != true ]; then
        echo "Release $tag is already public; its published assets are unchanged."
        exit 0
    fi
    gh release edit "$tag" --notes-file "$notes"
else
    gh release create "$tag" --draft --verify-tag \
        --title "Caerus ${tag#v}" --notes-file "$notes"
fi
gh release upload "$tag" "$dist/caerus-void-linux-x86_64-glibc.tar.gz" "$dist/SHA256SUMS" --clobber
gh release edit "$tag" --draft=false

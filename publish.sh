#!/usr/bin/env bash
# Publishes the version in Cargo.toml: builds the AppImage, signs its version, size and SHA-256 (version.signed, what the
# app's Update button reads) and uploads both to a GitHub release. First: raise the version, write its CHANGELOG section
# and push to main.
#   --dry-run   build and sign into dist/ without checking git or uploading anything
# Needs: what build-appimage.sh needs, openssl 3, python3, gh, and the signing key (STUTTERFREE_KEY to use another path).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"
KEY="${STUTTERFREE_KEY:-$HOME/.config/stutterfree-signing/key.pem}"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
APPIMAGE="dist/StutterFree-$VERSION-x86_64.AppImage"
DRY=""; [[ "${1:-}" == --dry-run ]] && DRY=1

if [[ -z "$DRY" ]]; then
    git fetch -q origin
    [[ -z "$(git status --porcelain)" && "$(git rev-parse HEAD)" == "$(git rev-parse origin/main)" ]] || { echo "Commit and push everything to main first." >&2; exit 1; }
fi
openssl pkey -in "$KEY" -pubout -outform DER | tail -c 32 | cmp - assets/update.pub || { echo "That isn't the key the app trusts." >&2; exit 1; }
NOTES="$(awk -v v="## $VERSION" '$0 == v {on=1; next} /^## / {on=0} on' CHANGELOG.md)"
[[ -n "$NOTES" ]] || { echo "CHANGELOG.md has no section for $VERSION." >&2; exit 1; }

./build-appimage.sh
[[ "$("$APPIMAGE" --version)" == "StutterFree $VERSION" ]] || { echo "The AppImage doesn't run, or it isn't $VERSION." >&2; exit 1; }

T="$(mktemp -d)"; trap 'rm -rf "$T"' EXIT
python3 -I - "$VERSION" "$APPIMAGE" > "$T/version.json" <<'PY'
import hashlib, json, pathlib, sys
data = pathlib.Path(sys.argv[2]).read_bytes()
print(json.dumps(dict(version=sys.argv[1], size=len(data), sha256=hashlib.sha256(data).hexdigest())))
PY
openssl pkeyutl -sign -rawin -inkey "$KEY" -in "$T/version.json" -out "$T/signature"
cat "$T/signature" "$T/version.json" > dist/version.signed
echo "signed: dist/version.signed"
[[ -z "$DRY" ]] || exit 0

# a draft until everything is uploaded: nobody sees half a release
gh release create "v$VERSION" "$APPIMAGE" dist/version.signed --draft --target main --title "v$VERSION" --notes "$NOTES

**Install:** download \`StutterFree-$VERSION-x86_64.AppImage\`, make it executable (\`chmod +x\`) and run it. \`--install-desktop\` adds it to your application menu. From 0.5.0 on, the app updates itself with its Update button."
gh release edit "v$VERSION" --draft=false --latest

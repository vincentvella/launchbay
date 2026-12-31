#!/usr/bin/env bash
# Builds a notarized Launchbay.dmg for people to download, and with --publish attaches it to a
# GitHub release v<version> (version from Cargo.toml).
#
#   scripts/release-app.sh             # build/release/Launchbay-<version>.dmg, notarized and stapled
#   scripts/release-app.sh --publish   # ...then gh release create v<version> with the DMG
#
# Local rather than in CI, so the Developer ID certificate stays in this Mac's keychain.
#
# Signing: LAUNCHBAY_SIGN_IDENTITY, default "Developer ID Application" (codesign matches it
# against the keychain, so it's enough while there is one such certificate).
# Notarizing: BASALT_NOTARY_PROFILE, or BASALT_NOTARY_KEY / _KEY_ID / _ISSUER; without those,
# the App Store Connect key launchbay uploads with (LAUNCHBAY_ASC_KEY_ID, _ISSUER_ID, _KEY_PATH).
set -euo pipefail

publish=false
[ "${1:-}" = "--publish" ] && publish=true

root="$(cd "$(dirname "$0")/.." && pwd)"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)"
identity="${LAUNCHBAY_SIGN_IDENTITY:-Developer ID Application}"
out="$root/app/build/release"
dmg="$out/Launchbay-$version.dmg"

if [ -z "${BASALT_NOTARY_PROFILE:-}" ] && [ -z "${BASALT_NOTARY_KEY_ID:-}" ]; then
  if [ -n "${LAUNCHBAY_ASC_KEY_ID:-}" ] && [ -n "${LAUNCHBAY_ASC_ISSUER_ID:-}" ]; then
    export BASALT_NOTARY_KEY_ID="$LAUNCHBAY_ASC_KEY_ID"
    export BASALT_NOTARY_ISSUER="$LAUNCHBAY_ASC_ISSUER_ID"
    export BASALT_NOTARY_KEY="${LAUNCHBAY_ASC_KEY_PATH:-$HOME/.appstoreconnect/private_keys/AuthKey_$LAUNCHBAY_ASC_KEY_ID.p8}"
  else
    echo "no notarization credentials: set BASALT_NOTARY_PROFILE, BASALT_NOTARY_KEY/_KEY_ID/_ISSUER, or LAUNCHBAY_ASC_KEY_ID/_ISSUER_ID" >&2
    exit 1
  fi
fi
if [ -n "${BASALT_NOTARY_PROFILE:-}" ]; then
  notary=(--keychain-profile "$BASALT_NOTARY_PROFILE")
else
  notary=(--key "$BASALT_NOTARY_KEY" --key-id "$BASALT_NOTARY_KEY_ID" --issuer "$BASALT_NOTARY_ISSUER")
fi

if $publish && gh release view "v$version" >/dev/null 2>&1; then
  echo "release v$version already exists; bump the version in Cargo.toml first" >&2
  exit 1
fi

set -a; . "$root/scripts/posthog.env"; set +a
echo "==> Launchbay $version, signed as \"$identity\""
(cd "$root/app" && bun run package -- --sign "$identity" --notarize)

echo "==> $dmg"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
cp -R "$out/Launchbay.app" "$stage/"
ln -s /Applications "$stage/Applications"
rm -f "$dmg"
hdiutil create -quiet -volname "Launchbay" -srcfolder "$stage" -format UDZO "$dmg"
codesign --force --sign "$identity" --timestamp "$dmg"

# The app inside is already notarized and stapled; notarizing the DMG too lets Gatekeeper accept
# the download itself offline, before it is opened.
echo "==> notarizing the DMG"
xcrun notarytool submit "$dmg" "${notary[@]}" --wait
xcrun stapler staple "$dmg"
spctl --assess --type open --context context:primary-signature "$dmg"

if $publish; then
  echo "==> publishing v$version"
  gh release create "v$version" "$dmg" --title "Launchbay $version" \
    --notes "Download Launchbay-$version.dmg, open it and drag Launchbay to Applications. On first launch, press Set up the daemon. See https://launchbay.build/docs/install."
fi
echo "==> done: $dmg"

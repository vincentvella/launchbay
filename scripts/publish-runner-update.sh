#!/usr/bin/env bash
# Ships a JavaScript-only change to Launchbay Runner as a JavaScript update:
# installed Runners download it at their next launch and run it at the one
# after, with no new release, signing or Intel build. See
# https://basaltjs.dev/docs/reference/updates.
#
#   scripts/publish-runner-update.sh            # runner/build/updates, signed, nothing uploaded
#   scripts/publish-runner-update.sh --publish  # ...then uploaded to the runner-js-updates release
#
# Only for changes to the Runner's JavaScript. Anything native -- a Basalt or
# React Native upgrade, a new capability package, the bundled launchbay binary --
# needs a release (scripts/release-app.sh, scripts/sign-runner.sh): an update is
# built for one runtime fingerprint, and Runners on other native code never see it.
#
# Signed with the key `react-native update-keys` wrote for the Runner, at
# ~/.config/basalt/update-keys/com.vincentvella.launchbay.runner.pem (or
# BASALT_UPDATE_KEY). Its public half is in runner/app.json.
#
# Hosted on one pre-release, runner-js-updates, rather than a release of its own
# each time: GitHub never makes a pre-release "latest", so the Runner's own
# app updater (src/update.rs), which reads the latest release, is unaffected.
set -euo pipefail
cd "$(dirname "$0")/.."

publish=false
[ "${1:-}" = "--publish" ] && publish=true

TAG=runner-js-updates
OUT=runner/build/updates
rm -rf "$OUT"
set -a; . scripts/posthog.env; set +a
(cd runner && ./node_modules/.bin/react-native publish-update --out build/updates)

if ! $publish; then
  echo "==> not uploaded; pass --publish to upload $OUT to the $TAG release"
  exit 0
fi

if ! gh release view "$TAG" >/dev/null 2>&1; then
  gh release create "$TAG" --prerelease --latest=false \
    --title "Launchbay Runner JavaScript updates" \
    --notes "JavaScript updates for Launchbay Runner, fetched by installed Runners (runner/app.json basalt.updates). Not for download: see the latest release for the app."
fi
gh release upload "$TAG" "$OUT"/* --clobber
echo "==> uploaded to https://github.com/vincentvella/launchbay/releases/tag/$TAG"

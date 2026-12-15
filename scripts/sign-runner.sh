#!/usr/bin/env bash
# Launchbay Runner, signed and notarized for both kinds of Mac: Apple silicon built here, Intel
# from the runner-intel workflow (Basalt builds for the machine it runs on, so Intel comes from
# GitHub's Intel runners; code signing doesn't care which CPU the code is for). Signs with Basalt's
# own signApp (inside out, hardened runtime, secure timestamp), notarizes and staples, and leaves
# runner/build/signed/Launchbay-Runner-<version>-{arm64,x86_64}.zip to hand out.
#
#   scripts/sign-runner.sh                  # Intel from the latest successful run on main
#   scripts/sign-runner.sh --run 123456     # ... or from this workflow run (a PR's, say)
#
# Credentials as for scripts/release-app.sh: a Developer ID Application identity in the keychain
# (LAUNCHBAY_SIGN_IDENTITY to pick one), and BASALT_NOTARY_* or LAUNCHBAY_ASC_KEY_ID/_ISSUER_ID.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
run_id=
[ "${1:-}" = "--run" ] && run_id="${2:?--run needs a workflow run id}"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)"
identity="${LAUNCHBAY_SIGN_IDENTITY:-Developer ID Application}"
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
out="$root/runner/build/signed"
rm -rf "$out"
mkdir -p "$out/arm64" "$out/x86_64"

echo "==> Launchbay Runner $version for Apple silicon: building here"
(cd "$root/runner" && bun install --frozen-lockfile >/dev/null && bun run package >/dev/null)
cp -R "$root/runner/build/release/Launchbay Runner.app" "$out/arm64/"

echo "==> for Intel: the runner-intel workflow's build"
if [ -z "$run_id" ]; then
  run_id="$(gh run list --workflow runner-intel.yml --branch main --status success -L 1 --json databaseId -q '.[0].databaseId')"
  [ -n "$run_id" ] || { echo "no successful runner-intel run on main yet; pass --run <id>" >&2; exit 1; }
fi
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
gh run download "$run_id" --repo vincentvella/launchbay --name Launchbay-Runner-x86_64 --dir "$tmp"
ditto -x -k "$tmp/Launchbay-Runner-x86_64.zip" "$out/x86_64/"

for arch in arm64 x86_64; do
  app="$out/$arch/Launchbay Runner.app"
  got="$(lipo -archs "$app/Contents/MacOS/basalt_appkit")"
  [ "$got" = "$arch" ] || { echo "$app is $got, not $arch" >&2; exit 1; }
  echo "==> signing and notarizing the $arch build"
  node -e '
    const r = require(process.argv[3] + "/runner/node_modules/basalt-core/dist/cli/releaseMacos.js");
    const [app, identity] = [process.argv[1], process.argv[2]];
    r.signApp(app, { identity, entitlements: null });
    r.notarizeApp(app, r.notaryCredentials(process.env));
  ' "$app" "$identity" "$root"
  spctl --assess --type execute "$app"
  mv "$out/$arch/Launchbay Runner.zip" "$out/Launchbay-Runner-$version-$arch.zip"
done
echo "==> done:"
ls -1 "$out"/*.zip

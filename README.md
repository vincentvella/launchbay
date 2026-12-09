# launchbay

Docs: https://launchbay.build

A local build and store-upload queue for Expo / React Native apps. A daemon runs jobs with a
per-lane concurrency limit (bays), so one iOS build runs at a time while Android builds run
alongside, and scheduled jobs wait for their time.

```bash
cargo build --release
launchbay daemon --limit android=2          # ios defaults to 1, other lanes to --default-limit (1)
launchbay add --lane ios -- bunx expo prebuild --platform ios
launchbay add --lane ios --at 21:30 -- ./scripts/upload.sh
launchbay ls            # --json for scripts
launchbay logs 3
launchbay cancel 3      # queued: dropped; running: SIGTERM to its process group, SIGKILL after 10s
launchbay retry 3
```

## Builds

```bash
launchbay build --platform all --profile production   # one job per platform, on its own lane
launchbay build --platform ios --simulator             # simulator .app, no signing
launchbay build --platform android --apk --at 02:00
```

Each build job:

1. Copies the git checkout (tracked and untracked-but-not-ignored files, like EAS) into
   `~/.launchbay/work/<app>-<hash>-<platform>-<n>`, so iOS and Android builds of one app run side by
   side. The path is the same for every build of that app and platform (a second slot when two
   overlap), which keeps native compiles cacheable. Ignored files such as `.env.local` are not
   copied; put build env in the eas.json profile.
2. Installs dependencies from the lockfile (bun, pnpm, yarn or npm, frozen).
3. Runs `expo prebuild` unless the native folder is committed (a bare project), same rule as EAS.
4. iOS: `xcodebuild archive` + `-exportArchive`, or a simulator build. Every app and extension
   target gets an installed profile for its bundle id and that profile's certificate from the
   login keychain, the same material `appsign install` puts on the Mac. The profile kind follows
   the eas.json profile: App Store by default, ad hoc for `distribution: internal`, development for
   `distribution: internal` with `developmentClient: true` (EAS uses ad hoc there; Xcode's
   development profiles, wildcard ones included, are what most Macs have), and enterprise for
   `ios.enterpriseProvisioning: "universal"`. Xcode-managed profiles (Xcode's team profiles) are
   used with automatic signing, others with manual signing. Launchbay never lets Xcode create
   certificates or profiles (no `-allowProvisioningUpdates`): Apple caps Distribution certificates
   per account. The team is
   `LAUNCHBAY_APPLE_TEAM_ID`, else `appleTeamId` from eas.json's submit profiles, else the team
   on the keychain's distribution certificate.
   Android: `gradlew :app:bundleRelease` (or `assembleRelease` for `--apk`), signed with the upload
   key from the project's `credentials.json` (the layout `eas-cli credentials` and `appsign install`
   write: `android.keystore.keystorePath`, `keystorePassword`, `keyAlias`, `keyPassword`), so each
   app gets its own key. Without one, `LAUNCHBAY_ANDROID_KEYSTORE`, `_KEYSTORE_PASSWORD`,
   `_KEY_ALIAS` (and optionally `_KEY_PASSWORD`) on the daemon are used; without those, the
   project's own release config, which for the Expo template is the debug key.
5. Copies the artifact to `~/.launchbay/artifacts/<job>/`; the workdir is deleted when the build ends.

Like EAS, a build runs the app's `package.json` lifecycle scripts if it has them:
`eas-build-pre-install` before step 2, `eas-build-post-install` after steps 2 and 3, then
`eas-build-on-success` or `eas-build-on-error` after step 4, and `eas-build-on-complete` last, with
`EAS_BUILD_STATUS` set to `finished` or `errored`. Each gets `EAS_BUILD_PLATFORM` and
`EAS_BUILD_PROFILE`, and runs through the app's package manager (`bun run`, `npm run`, ...). A
failing hook fails the build, except one that runs after the build already failed: its error is
logged and the build's own error stands.

Since every job starts from a fresh copy, Android builds use Gradle's local build cache
(`--build-cache`) and, when `ccache` is on the daemon's PATH, ccache for the native CMake builds
(`brew install ccache`). For Helm, that took a warm Android build from 184s to 74s, with every
native compile a ccache hit. Each build counts its own hits and misses (through `CCACHE_STATSLOG`,
so overlapping builds don't mix), prints them at the end of the log, and the History tab shows the
latest hit rate per kind.
Dependencies come from the package manager's own global cache.

Gradle gets the memory EAS gives it (`GRADLE_OPTS` with a 4 GB heap and 1 GB of metaspace) rather
than the 2 GB / 512 MB cap Expo's template writes into `gradle.properties`, unless the build
profile's `env` sets its own `GRADLE_OPTS`. A Gradle run (Flutter's included) that reports
`java.lang.OutOfMemoryError`, or prints nothing for 20 minutes, is stopped and the build fails,
rather than leaving a wedged JVM to hold the lane for hours. Stopping a job (this, or `launchbay cancel`) signals its
whole process tree, Gradle's daemon included, which leaves the job's process group.

After installing dependencies (before prebuild), an Expo build records its platform's native
fingerprint (`@expo/fingerprint`, which comes with Expo) and, for an app with expo-updates, the
runtime version that decides which OTA updates it takes. Both show under the job in `launchbay ls`
and the app. They're computed in the build's fresh copy, so they follow the lockfile, not whatever
is in your checkout's `node_modules`.

A build fails at once if the volume holding `~/.launchbay` has less than 10 GB free, instead of
running out partway through Xcode or Gradle; `launchbay prune` frees old artifacts and logs.

From an eas.json profile it reads `extends`, `env`, `distribution`, `developmentClient` and
`ios.enterpriseProvisioning` (which pick the export method, above), `autoIncrement`, `channel` (the
EAS Update channel, set as expo-updates' `expo-channel-name` header, as EAS does), `ios.simulator`, `ios.buildConfiguration`, `ios.scheme`,
`android.buildType` and `android.gradleCommand`. As on EAS, a `developmentClient` profile builds
Debug (`ios.buildConfiguration` `Debug`, `gradleCommand` `:app:assembleDebug`) unless it sets those
itself, which is what turns its dev launcher on. Everything else is ignored for now. Builds run
with `EXPO_RELEASE=1`, so an app config can leave dev-only plugins out.

With `autoIncrement`, the build number is one past the highest the store already has, read with
the submit profile's credentials (below) before the build starts. A store hiccup (a 5xx, a 429,
no answer) is retried after 5, 15 and 45 seconds; anything else, or a hiccup that outlasts that,
fails the build with the store's error rather than building with a number the store would reject.
Turn `autoIncrement` off to build with the project's own number.

Secrets that can't be committed (ignored files such as `.env.local` aren't copied) go in the
keychain: `launchbay secret set NAME` in the app's folder reads the value from stdin, and every
build of that app gets it as an environment variable (the profile's `env` wins on a clash).
`launchbay secret ls` lists the names, `rm` deletes one. Only names are written to disk
(`~/.launchbay/secrets.json`).

### Native Android apps

An app with no `package.json` and `gradlew` at its root is built as a native Android app: no JS
install, prebuild or hooks, just Gradle (`:app:bundleRelease`, or `:app:assembleRelease` with
`--apk`, or the profile's `android.gradleCommand` for another module). Keep its settings in
[`launchbay.toml`](#settings-without-easjson). Signing, ccache, `autoIncrement` (Groovy
`versionCode 1` or Kotlin `versionCode = 1` in `app/build.gradle(.kts)`) and uploads work as for
Expo apps; the Play package name comes from the submit profile's `applicationId`, else app.json,
else `applicationId` in `app/build.gradle(.kts)`.

### Native iOS apps

An app with no `package.json` and its `.xcodeproj` at the root is built as a native iOS app: no
JS install, prebuild or hooks. Its own `Podfile`, if any, is installed; a project without one
(Swift packages only) builds with `-project` instead of `-workspace`, and Xcode resolves its
packages. The scheme is the profile's `ios.scheme`, else the one named after the project. Signing,
export methods, `autoIncrement` (`agvtool`, so the project needs `VERSIONING_SYSTEM =
apple-generic`) and uploads work as for Expo apps. Keep its settings in `launchbay.toml`.

### Flutter apps

An app with a `pubspec.yaml` on the Flutter SDK is built with `flutter` (which must be on the
daemon's PATH: rerun `launchbay service install` after installing it). Every build runs `flutter
pub get`. Android is `flutter build appbundle` (or `apk` with `--apk`), signed with the same upload
key as other Android builds; Flutter's own bundle step needs the Android SDK's command-line tools.
iOS runs `flutter build ios --config-only`, then the usual archive, signing and export of
`ios/Runner`; `--simulator` is `flutter build ios --simulator`, a debug build, the only kind Flutter
makes for the simulator. With `autoIncrement` the store's next number goes in as
`--build-number`. Settings live in `launchbay.toml`; uploads and promotes work as for any app (set
`ascAppId` for iOS, since there's no app.json; Android's package comes from
`app/build.gradle(.kts)`).

### Settings without eas.json

An app without Expo can keep the same settings in `launchbay.toml` at its root: the same
`build` and `submit` profiles and field names as eas.json, written as TOML. When a project has
a `launchbay.toml`, launchbay reads it and ignores eas.json.

```toml
[build.production]
env = { API_URL = "https://api.example.com" }
ios = { scheme = "MyApp" }

[build.preview]
extends = "production"
android = { buildType = "apk" }

[submit.production]
ios = { ascApiKeyId = "ABC123", ascApiKeyIssuerId = "..." }
android = { serviceAccountKeyPath = "play.json", track = "internal" }
```

## Submit

```bash
launchbay build --platform all --submit               # each build queues its upload when it succeeds
launchbay submit --job 12                             # upload a finished build job's artifact
launchbay submit --path app-release.aab --at 09:00    # scheduled upload of a file
launchbay submit --job 12 --notes "Fixes pairing"     # with release notes (--notes-language, default en-US)
launchbay build --platform android --submit --notes "Fixes pairing"   # notes for the upload it queues
```

`--notes` (or the notes box behind the app's Submit to store button, or under Submit when built in
New build) goes on the new Play release
as its release notes, or, for an `.ipa`, on the uploaded build's TestFlight What to Test. The
TestFlight step runs after the upload, so if it fails (say, the API key lacks the role) the job
still succeeds and its log says why. The App Store's What's New is edited in the listings tab.

The store comes from the file: `.ipa` goes to App Store Connect, `.aab`/`.apk` to Google Play.
Uploads run on their own lanes (`ios-submit`, `android-submit`), so they don't hold up builds.
Settings come from eas.json's `submit` profiles (same field names as EAS, `extends` honoured),
and these environment variables, read by the daemon, take precedence:

| | env | eas.json `submit.<profile>` |
|---|---|---|
| iOS | `LAUNCHBAY_ASC_KEY_ID`, `LAUNCHBAY_ASC_ISSUER_ID` | `ios.ascApiKeyId`, `ios.ascApiKeyIssuerId` |
| | `LAUNCHBAY_ASC_KEY_PATH` (optional) | `ios.ascApiKeyPath` |
| Android | `LAUNCHBAY_PLAY_SERVICE_ACCOUNT` | `android.serviceAccountKeyPath` |
| | | `android.track` (default `internal`), `releaseStatus`, `rollout`, `changesNotSentForReview`, `applicationId` |

iOS uploads use `xcrun altool --upload-package --wait` with an App Store Connect API key, so the job
ends when Apple has processed the build and it's on TestFlight. A network or server error from altool is
retried after 30 seconds, 2 minutes and 5 minutes; a rejected build fails at once. If a retry is
turned away as a redundant upload, an earlier attempt delivered the build and the job succeeds. Without a key path, altool looks
for `AuthKey_<id>.p8` in `~/.appstoreconnect/private_keys`. Android uploads use the Play Edits API
with a service account: create an edit, upload, set the track release, commit; a failed step
deletes the edit so it doesn't block the next upload. The package name comes from
`applicationId` or `expo.android.package` in app.json.

## Release: build or OTA update

```bash
launchbay release --platform all                    # in the app's folder; --ref v1.3.0 for a tag
launchbay release --platform all --submit           # and upload what it builds
```

A release builds only what needs building. For each platform it fingerprints the app (in a fresh
copy, after installing dependencies) and looks for an earlier successful device build of the same
app, platform and profile with the same native fingerprint and runtime version. If there is one,
only JavaScript changed: it publishes an OTA update with `eas update` to the build profile's
`channel` instead of building (no build minutes; EAS Update is metered by monthly active users).
Otherwise it builds, and with `--submit` uploads, like `launchbay build`.

The update half needs expo-updates in the app, a `channel` in the build profile, and eas-cli logged
in on the daemon's account, or an `EXPO_TOKEN` (`launchbay secret set EXPO_TOKEN`). Builds from
before Launchbay recorded fingerprints don't count, so an app's first release always builds. The
app's New build form has a **Release** toggle for the same thing.

## Release tags

```bash
launchbay build --platform all --ref v1.2.0          # build a tag, branch or commit, not the working tree
launchbay tags watch --pattern 'v*' --submit         # build (and upload) every new matching tag
launchbay tags watch --pattern 'v*' --release        # release each new tag: OTA update if native is unchanged
launchbay tags ls
launchbay tags unwatch --pattern 'v*'
```

`--ref` builds the commit's files as `git archive` has them, so uncommitted edits and untracked
files stay out, and its settings come from that commit's own eas.json or launchbay.toml. A watch
remembers the tags that match when it's made as already built; the daemon then runs `git fetch
--tags` for each watched app at start and every 5 minutes, and queues a `--ref` build of each new
match (with `--platform`, `--profile` and `--submit` from the watch), once. With `--release`, each
new tag goes through [`launchbay release`](#release-build-or-ota-update) instead: an OTA update when
the native layer hasn't changed since a successful build, else a build. Watches are in
`~/.launchbay/tag-watches.json`, handled tags in `tag-seen.json`.

## Promote

```bash
launchbay promote --platform android --to production                  # newest internal release, to everyone
launchbay promote --platform android --to production --rollout 0.1    # staged rollout to 10%
launchbay promote --platform android --to production --rollout 0.5 --from production --at 09:00
launchbay promote --platform android --to beta --version-code 42
launchbay promote --platform ios --to app-store                       # newest processed build to App Review
launchbay promote --platform ios --to app-store --build-number 7
```

Moves a release that's already on Play to another track, in one edit, as a job on the
`android-submit` lane. It takes the newest release on `--from` (default `internal`), keeping its
name and release notes, or `--version-code`. `--rollout` below 1 makes a staged rollout; raising
it later (with `--from production`), up to 1, widens or completes it. While the app has never
been published, Play only accepts `--status draft` on production. Credentials and
`changesNotSentForReview` come from the submit profile, as for uploads.

On iOS it sends a TestFlight build (the newest processed one, or `--build-number`) to App Review,
on the `ios-submit` lane: it attaches the build to the App Store version for its version string,
renaming the editable version (such as the "1.0" App Store Connect makes with the app) or creating
one if there is none, then submits. Store metadata (screenshots, description, what's new, export
compliance) has to be filled in App Store Connect first; if anything is missing, the job fails with
Apple's message. The version is released the way it's set in App Store Connect (automatically by
default).

## Store listings

The desktop app's **Store listings** view edits the text and images on an app's App Store and
Google Play pages, per locale, with every version kept:

- **Pull from store** saves what the store has now as one snapshot per locale.
- Edit a locale and **Save edit**; changed fields show what the store has. Adding a locale starts
  from a copy of the one on screen. **History** loads any earlier version back into the editor.
- **Push** sends each locale's newest edit, then pulls again, so the history records what landed.

Pulls and pushes are jobs on the platform's submit lane, with the submit profile's credentials
(`production` by default). On iOS a push writes only the fields that changed, to the app info and
App Store version being prepared (else the live ones); Apple refuses fields locked in the current
state, such as the description of a version that's already out, and the job fails with its message.
Missing locales are created. Screenshots are the version's iPhone 6.9", iPhone 6.5" and iPad 13"
sets (up to 10 each; other display types are left alone): a push keeps the screenshots the store
already has, uploads new ones, deletes removed ones and puts the set in the new order, and refuses
if the store's set changed since the last pull. The App Store icon comes from the build, so it's
shown, not pushed. On
Google Play a push is one edit: the listing text, then each image that changed (icon, feature
graphic, and the phone, 7-inch and 10-inch screenshot sets, up to 8 each, replaced whole so their
order holds), then the release notes, then a commit; a failed step deletes the edit. Release notes
belong to the newest release on the submit profile's `track` (`internal` by default): a pull shows
each listing locale's notes and a push rewrites the changed ones on that release.

Images are stored once each, named by their sha256, in `~/.launchbay/blobs`; snapshots refer to
them by hash.

## Store screenshots

`launchbay screenshots [--platform ios|android|all] [--locale en-US]` (or **Capture screenshots**
in the app's Store listings) captures the store screenshots instead of you taking them by hand,
and saves them as an edited listing snapshot to review and push like any other edit. The app's
`launchbay.json` says what to capture:

```json
{
  "screenshots": {
    "profile": "screenshots",
    "appearance": "dark",
    "routes": ["/", "/remote?mode=keypad", "/settings"],
    "ios": { "APP_IPHONE_67": "iPhone 17 Pro Max", "APP_IPAD_PRO_3GEN_129": "iPad Pro 13-inch (M5)" },
    "android": { "phoneScreenshots": "Medium_Phone_API_35" }
  }
}
```

Routes are Expo Router paths, and each set (the listing's screenshot sets) names the simulator or
AVD to capture it on. The job builds `profile` (an iOS simulator app, an APK) with launchbay's
own build, so that profile's `env` can switch on a screenshot mode with fake data (Helm's
`EXPO_PUBLIC_STORE_SCREENSHOTS` makes it look connected to a TV). Then for each device it boots it
if needed, sets a 9:41 status bar with full battery and signal (`simctl status_bar`, Android's
demo mode), installs the build, opens each route, waits `wait` seconds (default 5) and captures.
A missing simulator or AVD fails with the list of the ones there are; launchbay never creates
them. Sizes App Store Connect would refuse are flagged in the log.

How a route is opened: Android gets a deep link (`<expo.scheme>://<path>`). iOS asks for
confirmation before opening a deep link sent by `simctl openurl`, which nothing can answer, so the
app is launched with `-route <path>` instead. That lands in NSUserDefaults, so the app's screenshot
build reads it with React Native's `Settings.get('route')` and navigates there (see Helm's
`src/lib/screenshots.ts`).

`"backend": "web"` needs no Xcode or emulator (so it runs on Linux too): it runs `expo export
--platform web` (`expo.web.output` must be `static` or `single`), serves it locally and captures
each route in headless Chrome at each set's store size, framed at the device's CSS width. The
look is close to native but not the same (browser text rendering, no status bar), and the app has
to build for web, native modules stubbed.

## Live updates

```bash
launchbay watch          # job changes as they happen (--json for raw events)
launchbay logs -f 12     # stream a job's log until it ends; exit code 0 only if it succeeded
```

## Desktop app

`app/` is a macOS app on [Basalt](https://basaltjs.dev) (React Native on the desktop), styled with
Tailwind through Uniwind. It shows the queue live, streams the selected job's log, and can queue
builds (with a folder picker), cancel, retry, submit and promote, and edit store listings. Each app shows
with its icon, from `expo.icon` in its app.json.

The History tab groups finished builds by project and kind (platform, profile, `--simulator` or
`--apk`). For each kind it shows the success rate, the median and last duration of successful runs,
and the last 20 runs as bars; clicking a bar opens that job. It covers the 200 most recent jobs,
the ones the daemon sends the app. Android kinds also show the ccache hit rate of their latest
successful build.

A finished upload or promote job has a Promote button. It queues the same job as `launchbay
promote` for that app and profile: on Android from a track (or a version code) to another, with an
optional rollout or draft status; on iOS, a build to App Review. After a promote, From starts at
the track it moved the release to, so widening a staged rollout only needs the new fraction.

```bash
cargo install --path .        # launchbay on PATH, at a path that survives `cargo clean`
launchbay service install     # the daemon as a launchd agent: at login, restarted if it dies
cd app && bun install
bun run package               # build/release/Launchbay.app: self-contained, ad hoc signed
```

Drag `Launchbay.app` into Applications. The app carries its own `launchbay` binary
(`Contents/Resources/bin/launchbay`, built by `bun run package` and listed in app.json's
`basalt.resources`), so it doesn't need `cargo install`: when no daemon is running it offers **Set
up the daemon**, which runs that binary's `service install` from your login shell (`$SHELL -il`),
so the agent captures the same environment a terminal would. Settings you only export in one terminal session
aren't in the login shell, so put `LAUNCHBAY_*` in `~/.zprofile` or `~/.zshrc` first. Run from
the disk image (or a copy macOS translocated), the app asks to be moved to Applications instead. It also shows the `ln -s` to put the
same binary on your PATH. It connects to `127.0.0.1:7717` and reconnects whenever
the daemon restarts. It doesn't start the daemon itself: launched from Finder, it has macOS's bare
GUI environment, with no Homebrew on PATH and none of your `LAUNCHBAY_*` settings, so builds
would fail. `launchbay service install` captures `PATH`, `JAVA_HOME`, `ANDROID_HOME`,
`ANDROID_SDK_ROOT` and every `LAUNCHBAY_*` variable from the shell you run it in into
`~/Library/LaunchAgents/com.vincentvella.launchbay.daemon.plist`; rerun it after changing them.
Arguments after `--` go to the daemon (`launchbay service install -- --limit android=2`). The
log is `~/.launchbay/daemon.log`; `launchbay service uninstall` removes the agent.

Running jobs outlive the daemon, so restarting it (to install a new build, say:
`cargo install --path . && launchctl kickstart -k gui/$(id -u)/com.vincentvella.launchbay.daemon`)
doesn't cost a build. Each job runs under `launchbay supervise`, which records how it ended in
`~/.launchbay/status/`; the next daemon picks still-running jobs back up, and takes the result of
any that finished while it was down from there.

The first `bun run package` compiles an optimized host into `app/.basalt/build-release`, which
takes a while; later runs reuse it. For development, run against Metro instead:

```bash
bun run macos -- --build   # first run compiles Hermes and React Native: tens of minutes
bun run macos              # later runs
```

It reads the token from `~/.launchbay/token` through the shell (`basalt-subprocess`), since the app's
JS has no file access. Like the CLI, it follows `LAUNCHBAY_HOME` and `LAUNCHBAY_PORT`, so a dev
build can talk to a second daemon. Metro defaults to port 8081; pass `-- --port <n>` if something else holds it.

## Releasing the app

```bash
scripts/release-app.sh             # app/build/release/Launchbay-<version>.dmg, notarized
scripts/release-app.sh --publish   # ...and a GitHub release v<version> with it
```

Packages the app signed with the Developer ID in the keychain (`LAUNCHBAY_SIGN_IDENTITY`, default
`Developer ID Application`) and notarized (Basalt's `package-macos --notarize`), puts it in a DMG
beside an Applications link, then signs, notarizes and staples the DMG too. Notarization uses
`BASALT_NOTARY_*` if set, else the same App Store Connect key uploads use (`LAUNCHBAY_ASC_*`).
The version comes from Cargo.toml; `--publish` refuses one that's already released. It runs on
this Mac rather than in CI, so the signing certificate never leaves the keychain.

## API

HTTP on `127.0.0.1:7717`, authenticated with `Authorization: Bearer <token>` or `?token=<token>`
(for WebSocket clients that can't set headers). Every message is JSON.

| | |
|---|---|
| `GET /jobs?limit=N` | recent jobs, newest first |
| `POST /jobs` | `{lane, cmd: [..], cwd, scheduled_at?}` queues a job |
| `GET /jobs/{id}` | one job |
| `POST /jobs/{id}/cancel` / `retry` | cancel, or queue a copy |
| `GET /jobs/{id}/log` | the log so far, as text |
| `WS /events` | `{type: "snapshot", jobs}` on connect, then `{type: "job", job}` on every change (a new snapshot if the client falls behind) |
| `GET /listings?project=P&platform=ios\|android` | an app's listing snapshots, newest first |
| `POST /listings` | `{project, platform, locale, fields, images}` saves an edit |
| `POST /listings/pull` / `push` | `{project, platform, profile?, ids?, at?}` queues a pull, or a push of the edits `ids` |
| `POST /blobs` / `POST /blobs/import` | a PNG or JPEG as the body, or `{path}` of one; returns `{hash}` |
| `GET /blobs/{hash}` | a stored image |
| `GET /icon?project=P` | the app's icon from its Expo config (app.json, or app.config.* via `expo config`) |
| `GET /projects` | apps with jobs or listings whose folders still exist, most recently used first |
| `POST /projects/hide` | `{project}` takes an app out of `/projects` until its next job |
| `POST /screenshots` | `{project, platform: ios\|android\|all, locale?, at?}` queues screenshot jobs (see Store screenshots) |
| `WS /jobs/{id}/log/ws` | `{type: "log", id, data}` from the start of the log, live while it runs, then `{type: "end", job}` and close |

## State

State lives in `~/.launchbay` (`LAUNCHBAY_HOME` overrides): `launchbay.db` (SQLite), `logs/<id>.log`,
`blobs/<sha256>` (listing images),
and `token`, the bearer token for the HTTP API on `127.0.0.1:7717` (`LAUNCHBAY_PORT`).

When a job succeeds or fails, the daemon posts a macOS notification (project, job and what it
ran), so a long build doesn't need the app open; `launchbay daemon --no-notify` turns that off.

Artifacts and logs are pruned when the daemon starts and every 6 hours after: a job that finished
more than 30 days ago loses `artifacts/<id>/` and `logs/<id>.log`, except the 3 newest successful
builds of each project and platform, and any artifact a queued submit still names. The job itself
stays in the list and the History tab. `launchbay daemon --keep-days N --keep-builds N` changes
the policy (`--keep-days 0` turns it off); `launchbay prune [--days N] [--keep N]` prunes now.
The same pass deletes listing images in `blobs/` that no snapshot uses any more, once they're a day
old (an image just imported may still be waiting in an unsaved edit).

A job whose supervisor is gone too, with no recorded result (the Mac restarted mid-build, say), is
marked failed when the daemon next starts.

`scripts/e2e.sh` checks all of the above against a real daemon.

/**
 * Whether the app is running from somewhere that won't last: the mounted disk image (the app at a
 * volume's root), or the temporary read-only copy macOS makes of a downloaded app that wasn't
 * moved with Finder (App Translocation). The daemon would run from inside the app, so setting it
 * up from there would leave the agent pointing at a path that's gone after an eject or a restart.
 */
export function isTransientLocation(resources: string): boolean {
  return resources.includes('/AppTranslocation/') || /^\/Volumes\/[^/]+\/[^/]+\.app\//.test(resources);
}

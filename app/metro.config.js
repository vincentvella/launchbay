const {getDefaultConfig} = require('expo/metro-config');
const {withDesktopPlatforms} = require('basalt-core/metro-config');
const {withUniwindConfig} = require('uniwind/metro');

const basalt = withDesktopPlatforms(getDefaultConfig(__dirname));
const basaltResolve = basalt.resolver.resolveRequest;

const config = withUniwindConfig(basalt, {
  cssEntryFile: './global.css',
  dtsFile: './uniwind-types.d.ts',
});
const uniwindResolve = config.resolver.resolveRequest;

// Basalt's packages replace pieces of react-native (its View, for one) and import react-native
// themselves. Uniwind leaves react-native's own imports alone but not these, so it would point
// Basalt's View at Uniwind's View, which wraps react-native's View, which is Basalt's: a cycle
// that leaves View undefined at startup. Resolve requests from Basalt's packages with Basalt alone.
const fromBasalt = /[\\/]node_modules[\\/]basalt-[^\\/]+[\\/]/;
config.resolver.resolveRequest = (context, moduleName, platform) =>
  fromBasalt.test(context.originModulePath)
    ? basaltResolve(context, moduleName, platform)
    : uniwindResolve(context, moduleName, platform);

// Metro caches EXPO_PUBLIC_ values into the code, so a release after a development build would miss its key.
config.cacheVersion = `${config.cacheVersion ?? ''}${process.env.EXPO_PUBLIC_POSTHOG_KEY ?? ''}${process.env.EXPO_PUBLIC_POSTHOG_HOST ?? ''}`;

module.exports = config;

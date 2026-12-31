// Anonymous usage counts and error reports, sent to PostHog under a random ID.
// Never send an app's name, a path, a profile, a queue's address, release notes or anything typed.
// The same file as in ../../runner/src: usage.test.ts fails when the two differ.
import AsyncStorage from '@react-native-async-storage/async-storage';
import { PostHog, PostHogPersistedProperty, type PostHogOptions } from 'posthog-react-native';
import { useEffect, useState } from 'react';

import { expo } from '../app.json';

const CHOICE = 'usage';

let client: PostHog | undefined;

type BeforeSend = Extract<NonNullable<PostHogOptions['before_send']>, (...args: never[]) => unknown>;
type Trace = { frames?: { filename?: string }[] };

// Messages React Native itself writes, which name code. Any other could quote a path, an app's name or the daemon's answer.
const SAFE_MESSAGE =
  /^(Cannot (read|set) propert(y|ies) '[\w$]+' of (undefined|null)|Cannot read property of (undefined|null)|Property '[\w$]+' doesn't exist|(undefined|null|Object) is not a function|Cannot convert (undefined|null) value to object|iterator method is not callable|Maximum call stack size exceeded.*|Network request failed|Aborted)$/;

// The path to the app can hold the person's user name.
const withoutHome = (trace?: Trace) =>
  trace && { ...trace, frames: trace.frames?.map((f) => ({ ...f, filename: f.filename?.replace(/\/Users\/[^/]+/, '~') })) };

/** The last stop before anything leaves this Mac: adds which app it is, and takes out links, error messages and user names. */
export const clean: BeforeSend = (event) => {
  const { url, $exception_list, $exception_message, $exception_steps, ...properties } = event.properties ?? {};
  if (Array.isArray($exception_list)) {
    properties.$exception_list = ($exception_list as { stacktrace?: Trace; value?: string }[]).map((e) => ({
      ...e,
      stacktrace: withoutHome(e.stacktrace),
      value: SAFE_MESSAGE.test(e.value ?? '') ? e.value : 'Message removed',
    })) as never;
  }
  return { ...event, properties: { ...properties, app: expo.slug } };
};

/** Made only while sharing is on: even opted out, the library fetches its settings from PostHog. */
function start(key: string): void {
  client ??= new PostHog(key, {
    host: process.env.EXPO_PUBLIC_POSTHOG_HOST || 'https://us.i.posthog.com',
    customStorage: AsyncStorage,
    // The library can't look these up on a Mac, and doesn't count opens without a build number.
    customAppProperties: {
      $app_name: expo.name,
      $app_version: expo.version,
      $app_build: expo.version,
      $app_namespace: expo.ios.bundleIdentifier,
      $os_name: 'macOS',
      $device_type: 'Desktop',
    },
    personProfiles: 'never',
    disableGeoip: true,
    disableSurveys: true,
    disableRemoteFeatureFlags: true,
    before_send: clean,
    errorTracking: { autocapture: { uncaughtExceptions: true, unhandledRejections: true, console: [] } },
  });
}

export function capture(event: string, extra: Record<string, boolean | string> = {}): void {
  client?.capture(event, extra);
}

export function captureError(error: unknown): void {
  client?.captureException(error);
}

/**
 * Counts the screen showing (null while it isn't known yet) and holds the person's choice, on until they
 * turn it off. `on` is null, and nothing is sent, in builds without a key and until the choice has been read.
 */
export function useUsage(screen: string | null): { on: boolean | null; setOn: (on: boolean) => void } {
  const key = process.env.EXPO_PUBLIC_POSTHOG_KEY;
  const [on, setOn] = useState<boolean | null>(null);

  useEffect(() => {
    if (key?.startsWith('phc_')) {
      AsyncStorage.getItem(CHOICE).then(
        (choice) => {
          if (choice !== 'off') {
            start(key);
          }
          setOn(choice !== 'off');
        },
        () => {},
      );
    }
  }, [key]);

  useEffect(() => {
    if (on && screen) {
      client?.screen(screen);
    }
  }, [on, screen]);

  function choose(next: boolean): void {
    AsyncStorage.setItem(CHOICE, next ? 'on' : 'off').catch(() => {});
    if (next) {
      start(key!);
      client?.optIn();
    } else {
      // Forgets the ID, so turning it back on starts as someone new.
      client?.reset();
      client?.setPersistedProperty(PostHogPersistedProperty.Queue, null); // reset keeps what hasn't been sent yet
      client?.optOut();
    }
    setOn(next);
  }

  return { on, setOn: choose };
}

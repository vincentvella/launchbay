import type { Platform } from './api';

/** Screenshot sets per store, stored in a listing's images as `<set>.1`, `<set>.2`, ... in order. */
export const SCREENSHOT_SETS: Record<Platform, { key: string; label: string }[]> = {
  android: [
    { key: 'phoneScreenshots', label: 'Phone screenshots' },
    { key: 'sevenInchScreenshots', label: '7-inch tablet screenshots' },
    { key: 'tenInchScreenshots', label: '10-inch tablet screenshots' },
  ],
  ios: [
    { key: 'APP_IPHONE_67', label: 'iPhone 6.9" screenshots' },
    { key: 'APP_IPHONE_65', label: 'iPhone 6.5" screenshots' },
    { key: 'APP_IPAD_PRO_3GEN_129', label: 'iPad 13" screenshots' },
  ],
};

/** How many screenshots a set can hold on each store. */
export const MAX_SCREENSHOTS: Record<Platform, number> = { android: 8, ios: 10 };
const MOST = Math.max(...Object.values(MAX_SCREENSHOTS));

/** The set's hashes in order. */
export function screenshots(images: Record<string, string>, set: string): string[] {
  const shots: string[] = [];
  for (let n = 1; n <= MOST; n++) {
    const hash = images[`${set}.${n}`];
    if (hash) {
      shots.push(hash);
    }
  }
  return shots;
}

/** `images` with the set replaced by `hashes` (renumbered from 1, at most `max`). */
export function withScreenshots(
  images: Record<string, string>,
  set: string,
  hashes: string[],
  max: number,
): Record<string, string> {
  const rest = Object.fromEntries(Object.entries(images).filter(([k]) => !k.startsWith(`${set}.`)));
  const numbered = hashes.slice(0, max).map((hash, i) => [`${set}.${i + 1}`, hash]);
  return { ...rest, ...Object.fromEntries(numbered) };
}

/** Moves the screenshot at `from` one place left (-1) or right (1). */
export function moveScreenshot(hashes: string[], from: number, by: -1 | 1): string[] {
  const to = from + by;
  if (to < 0 || to >= hashes.length) {
    return hashes;
  }
  const out = [...hashes];
  [out[from], out[to]] = [out[to], out[from]];
  return out;
}

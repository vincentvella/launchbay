/** Play screenshot sets, stored in a listing's images as `phoneScreenshots.1` .. `.8`, in order. */
export const SCREENSHOT_SETS = [
  { key: 'phoneScreenshots', label: 'Phone screenshots' },
  { key: 'sevenInchScreenshots', label: '7-inch tablet screenshots' },
  { key: 'tenInchScreenshots', label: '10-inch tablet screenshots' },
] as const;

export const MAX_SCREENSHOTS = 8;

/** The set's hashes in order. */
export function screenshots(images: Record<string, string>, set: string): string[] {
  const shots: string[] = [];
  for (let n = 1; n <= MAX_SCREENSHOTS; n++) {
    const hash = images[`${set}.${n}`];
    if (hash) {
      shots.push(hash);
    }
  }
  return shots;
}

/** `images` with the set replaced by `hashes` (renumbered from 1, at most MAX_SCREENSHOTS). */
export function withScreenshots(images: Record<string, string>, set: string, hashes: string[]): Record<string, string> {
  const rest = Object.fromEntries(Object.entries(images).filter(([k]) => !k.startsWith(`${set}.`)));
  const numbered = hashes.slice(0, MAX_SCREENSHOTS).map((hash, i) => [`${set}.${i + 1}`, hash]);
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

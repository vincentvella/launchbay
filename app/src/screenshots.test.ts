import { expect, test } from 'bun:test';

import { moveScreenshot, screenshots, withScreenshots } from './screenshots';

const images = { icon: 'i', 'phoneScreenshots.1': 'a', 'phoneScreenshots.2': 'b', 'tenInchScreenshots.1': 't' };

test('reads a set in order and replaces it renumbered, leaving other images alone', () => {
  expect(screenshots(images, 'phoneScreenshots')).toEqual(['a', 'b']);
  expect(screenshots(images, 'sevenInchScreenshots')).toEqual([]);
  expect(withScreenshots(images, 'phoneScreenshots', ['b'], 8)).toEqual({
    icon: 'i',
    'phoneScreenshots.1': 'b',
    'tenInchScreenshots.1': 't',
  });
  const eleven = Array.from({ length: 11 }, (_, i) => `h${i}`);
  expect(Object.keys(withScreenshots({}, 'phoneScreenshots', eleven, 8))).toHaveLength(8);
  const ten = withScreenshots({}, 'APP_IPHONE_67', eleven, 10);
  expect(screenshots(ten, 'APP_IPHONE_67')).toEqual(eleven.slice(0, 10));
});

test('moves a screenshot within bounds', () => {
  expect(moveScreenshot(['a', 'b', 'c'], 1, -1)).toEqual(['b', 'a', 'c']);
  expect(moveScreenshot(['a', 'b'], 1, 1)).toEqual(['a', 'b']);
});

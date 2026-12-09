import { expect, test } from 'bun:test';

import { isTransientLocation } from './install';

test('the disk image and a translocated copy are no place to set up from', () => {
  expect(isTransientLocation('/Volumes/Launchbay/Launchbay.app/Contents/Resources')).toBe(true);
  expect(
    isTransientLocation('/private/var/folders/zt/x/T/AppTranslocation/298415E3/d/Launchbay.app/Contents/Resources'),
  ).toBe(true);
  expect(isTransientLocation('/Applications/Launchbay.app/Contents/Resources')).toBe(false);
  expect(isTransientLocation('/Users/me/Applications/Launchbay.app/Contents/Resources')).toBe(false);
  // An Applications folder on an external drive is a lasting home.
  expect(isTransientLocation('/Volumes/Work/Applications/Launchbay.app/Contents/Resources')).toBe(false);
});

import { expect, test } from 'bun:test';

import { shellQuote } from './shell';

test('a quoted word reaches the shell unchanged, quotes and spaces included', () => {
  for (const word of ['/Applications/Launchbay.app/Contents/Resources/bin/launchbay', "it's here", 'a b $HOME `x` "q"']) {
    const out = Bun.spawnSync(['sh', '-c', `printf %s ${shellQuote(word)}`]).stdout.toString();
    expect(out).toBe(word);
  }
});

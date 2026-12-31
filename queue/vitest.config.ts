import { cloudflareTest } from '@cloudflare/vitest-plugin';
import { defineConfig } from 'vitest/config';

export default defineConfig({
  plugins: [
    cloudflareTest({
      wrangler: { configPath: './wrangler.jsonc' },
      // A short lease so tests can watch one run out.
      miniflare: { bindings: { SETUP_TOKEN: 'setup-secret', LEASE_MS: '2000' } },
    }),
  ],
});

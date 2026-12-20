import { afterEach, describe, expect, it, vi } from 'vitest';
import { withBase } from '../src/lib/base-links.mts';

// Starlight and its plugins ship TypeScript sources that only Astro can load: stand-ins keep the
// options the config passes to them.
vi.mock('@astrojs/starlight', () => ({
  default: (options: object) => ({ name: 'starlight', options }),
}));
vi.mock('starlight-links-validator', () => ({
  default: () => ({ name: 'starlight-links-validator' }),
}));

interface Config {
  base: string;
  build: { format: string };
  trailingSlash: string;
  integrations: { options: { plugins: { name: string }[] } }[];
}

/** The site config, imported fresh so that SITE_BASE is read again. */
async function loadConfig(): Promise<Config> {
  vi.resetModules();
  return (await import('../astro.config.mjs')).default as unknown as Config;
}

afterEach(() => {
  vi.unstubAllEnvs();
});

describe('the Astro config', () => {
  it('uses / as base when SITE_BASE is not set', async () => {
    vi.stubEnv('SITE_BASE', undefined);
    expect((await loadConfig()).base).toBe('/');
  });

  it('takes the base from SITE_BASE', async () => {
    vi.stubEnv('SITE_BASE', '/repo/');
    expect((await loadConfig()).base).toBe('/repo/');
  });

  it('publishes a page without a trailing slash', async () => {
    const config = await loadConfig();
    expect(config.build.format).toBe('preserve');
    expect(config.trailingSlash).toBe('never');
  });

  it('uses the Helix theme and fails the build on dead links', async () => {
    const [starlight] = (await loadConfig()).integrations;
    expect(starlight?.options.plugins.map((p) => p.name)).toEqual([
      '@gravionlabs/helix-starlight',
      'starlight-links-validator',
    ]);
  });
});

describe('the base of the links', () => {
  it('adds the base to a link from the site root only', () => {
    expect(withBase('/guide', '/repo/')).toBe('/repo/guide');
    expect(withBase('/', '/repo/')).toBe('/repo/');
    expect(withBase('/repo/guide', '/repo/')).toBe('/repo/guide');
    expect(withBase('https://example.org/x', '/repo/')).toBe('https://example.org/x');
    expect(withBase('//example.org/x', '/repo/')).toBe('//example.org/x');
    expect(withBase('#section', '/repo/')).toBe('#section');
  });
});

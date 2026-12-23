import { afterEach, describe, expect, it, vi } from 'vitest';
import { withBase } from '../src/lib/base-links.mts';
import { publishedPath } from '../src/lib/published-path.mts';

// Starlight and its plugins ship TypeScript sources that only Astro can load: stand-ins keep the
// options the config passes to them.
vi.mock('@astrojs/starlight', () => ({
  default: (options: object) => ({ name: 'starlight', options }),
}));
vi.mock('@gravionlabs/helix-starlight', () => ({
  default: (options: object) => ({ name: '@gravionlabs/helix-starlight', options }),
}));
vi.mock('starlight-links-validator', () => ({
  default: () => ({ name: 'starlight-links-validator' }),
}));

interface Theme {
  name: string;
  options: { brand: { light: string; dark: string }; nav: { text: string; link: string }[] };
}

interface Config {
  site: string;
  base: string;
  build: { format: string };
  trailingSlash: string;
  integrations: {
    name: string;
    options: {
      plugins: Theme[];
      editLink: { baseUrl: string };
      head: { attrs: { property: string; content: string } }[];
    };
  }[];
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

  it('writes the redirects after Starlight has built its search index', async () => {
    const names = (await loadConfig()).integrations.map((i) => i.name);
    expect(names).toEqual(['starlight', 'slash-redirects']);
  });
});

describe('the look of the site', () => {
  it('has a brand color for each theme and the full navigation', async () => {
    const [starlight] = (await loadConfig()).integrations;
    const theme = starlight?.options.plugins[0]?.options;
    expect(theme?.brand).toEqual({ light: '#0f766e', dark: '#5eead4' });
    expect(theme?.nav.map((n) => n.text)).toEqual(['Docs', 'Commands', 'Changelog', 'GitHub']);
  });

  it('links each page to its source', async () => {
    const [starlight] = (await loadConfig()).integrations;
    expect(starlight?.options.editLink.baseUrl).toBe('https://github.com/GravionLabs/pinax/edit/main/site/');
  });

  it('names the published address and its preview picture', async () => {
    vi.stubEnv('SITE_BASE', '/pinax/');
    const config = await loadConfig();
    expect(config.site).toBe('https://gravionlabs.github.io');
    const image = config.integrations[0]?.options.head.find((h) => h.attrs.property === 'og:image');
    expect(image?.attrs.content).toBe('https://gravionlabs.github.io/pinax/preview.png');
  });

  it('publishes a page without .html', () => {
    expect(publishedPath('/pinax/commands.html')).toBe('/pinax/commands');
    expect(publishedPath('/pinax/commands.html/')).toBe('/pinax/commands');
    expect(publishedPath('/pinax/index.html')).toBe('/pinax/');
    expect(publishedPath('/pinax/')).toBe('/pinax/');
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

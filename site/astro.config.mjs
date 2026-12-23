import { unified } from '@astrojs/markdown-remark';
import starlight from '@astrojs/starlight';
import helixStarlight from '@gravionlabs/helix-starlight';
import { defineConfig } from 'astro/config';
import starlightLinksValidator from 'starlight-links-validator';
import { remarkBaseLinks } from './src/lib/base-links.mts';
import { slashRedirects } from './src/lib/slash-redirects.mts';

// `/<repository>/` on GitHub Pages; the workflow sets SITE_BASE.
const base = process.env['SITE_BASE'] ?? '/';
// The host of GitHub Pages; the path is `base`. With it Starlight writes the sitemap and canonical links.
const site = 'https://gravionlabs.github.io';
const repository = 'https://github.com/GravionLabs/pinax';
// The picture of a shared link; crawlers take an absolute address only.
const preview = new URL(`${base.replace(/\/$/, '')}/preview.png`, site).href;

export default defineConfig({
  site,
  base,
  // `install.md` is built as `install.html` and published as `/install`.
  build: { format: 'preserve' },
  trailingSlash: 'never',
  // Adds `base` to the links of a page; Astro 7 needs the unified processor for remark plugins.
  markdown: { processor: unified({ remarkPlugins: [[remarkBaseLinks, { base }]] }) },
  integrations: [
    starlight({
      title: 'pinax',
      description: 'A local read mirror of GitHub issues for coding agents.',
      head: [
        { tag: 'meta', attrs: { property: 'og:image', content: preview } },
        { tag: 'meta', attrs: { property: 'og:image:width', content: '1200' } },
        { tag: 'meta', attrs: { property: 'og:image:height', content: '630' } },
        { tag: 'meta', attrs: { property: 'og:image:alt', content: 'pinax: GitHub issues, answered locally' } },
      ],
      customCss: ['./src/styles.css'],
      routeMiddleware: './src/route-data.ts',
      social: [{ icon: 'github', label: 'GitHub', href: repository }],
      editLink: { baseUrl: `${repository}/edit/main/site/` },
      sidebar: [
        { label: 'Start', items: ['install', 'quick-start'] },
        { label: 'Use', items: ['commands', 'mcp', 'gh-wrapper', 'report'] },
        { label: 'Background', items: ['refresh', 'configuration', 'library'] },
      ],
      plugins: [
        helixStarlight({
          // The teal of the logo; a lighter step on dark ground.
          brand: { light: '#0f766e', dark: '#5eead4' },
          logo: './src/assets/logo.svg',
          nav: [
            { text: 'Docs', link: '/install' },
            { text: 'Commands', link: '/commands' },
            { text: 'Changelog', link: `${repository}/blob/main/CHANGELOG.md` },
            { text: 'GitHub', link: repository },
          ],
          footer: 'Released under the MIT or Apache-2.0 license.',
        }),
        // A link that leads nowhere fails the build. The home page keeps its trailing slash.
        starlightLinksValidator({ exclude: [base] }),
      ],
    }),
    // After Starlight: `/install/` leads to `/install`.
    slashRedirects({ base, site }),
  ],
});

import { unified } from '@astrojs/markdown-remark';
import starlight from '@astrojs/starlight';
import helixStarlight from '@gravionlabs/helix-starlight';
import { defineConfig } from 'astro/config';
import starlightLinksValidator from 'starlight-links-validator';
import { remarkBaseLinks } from './src/lib/base-links.mts';

// `/<repository>/` on GitHub Pages; the workflow sets SITE_BASE.
const base = process.env['SITE_BASE'] ?? '/';

export default defineConfig({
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
      social: [{ icon: 'github', label: 'GitHub', href: 'https://github.com/GravionLabs/pinax' }],
      sidebar: [
        'install',
        'quick-start',
        'commands',
        'mcp',
        'gh-wrapper',
        'report',
        'configuration',
        'refresh',
        'library',
      ],
      plugins: [
        helixStarlight({
          // Placeholders: replace the brand color and the logo with your own.
          brand: '#0f766e',
          logo: './src/assets/logo.svg',
          nav: [{ text: 'Docs', link: '/install' }],
        }),
        // A link that leads nowhere fails the build. The home page keeps its trailing slash.
        starlightLinksValidator({ exclude: [base] }),
      ],
    }),
  ],
});

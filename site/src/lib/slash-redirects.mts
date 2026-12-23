import { mkdir, readdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import type { AstroIntegration } from 'astro';

/** A page that leads to `target` and keeps the query and the anchor of the address. */
export function redirectPage(target: string, site: string): string {
  return `<!doctype html>
<html lang="en">
<title>Redirecting</title>
<link rel="canonical" href="${new URL(target, site).href}">
<script>location.replace(${JSON.stringify(target)} + location.search + location.hash)</script>
<meta http-equiv="refresh" content="0; url=${target}">
<a href="${target}">${target}</a>
</html>
`;
}

/** Writes `<page>/index.html` beside each `<page>.html` of `dir`, except the home page and the 404 page. */
export async function writeSlashRedirects(dir: string, base: string, site: string): Promise<string[]> {
  const pages = (await readdir(dir, { recursive: true }))
    .map((file) => file.replaceAll('\\', '/'))
    .filter((file) => file.endsWith('.html') && !/(^|\/)index\.html$/.test(file) && file !== '404.html')
    .map((file) => file.slice(0, -'.html'.length))
    .sort();
  for (const page of pages) {
    await mkdir(join(dir, page), { recursive: true });
    await writeFile(join(dir, page, 'index.html'), redirectPage(`${base.replace(/\/$/, '')}/${page}`, site));
  }
  return pages;
}

/**
 * GitHub Pages serves `install.html` as `/install` but answers `/install/` with 404. This adds a redirect for that
 * form. List it after Starlight, so that neither the search index nor the link check sees the redirects.
 */
export function slashRedirects(options: { base: string; site: string }): AstroIntegration {
  return {
    name: 'slash-redirects',
    hooks: {
      'astro:build:done': async ({ dir, logger }) => {
        const pages = await writeSlashRedirects(fileURLToPath(dir), options.base, options.site);
        logger.info(`${pages.length} redirects for addresses with a trailing slash`);
      },
    },
  };
}

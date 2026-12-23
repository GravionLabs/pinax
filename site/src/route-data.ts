// With `site` set, Starlight names every page by the file Astro builds (`install.html`), which is not
// the address links use. The canonical link and `og:url` take the published one.
import { defineRouteMiddleware } from '@astrojs/starlight/route-data';
import { publishedPath } from './lib/published-path.mts';

export const onRequest = defineRouteMiddleware(({ locals, site, url }) => {
  const address = new URL(publishedPath(url.pathname), site).href;
  for (const { attrs } of locals.starlightRoute.head) {
    if (attrs?.['rel'] === 'canonical') attrs['href'] = address;
    if (attrs?.['property'] === 'og:url') attrs['content'] = address;
  }
});

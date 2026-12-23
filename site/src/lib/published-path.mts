/** The path a page is published at: `/install.html` and `/install.html/` as `/install`, the home page as its folder. */
export function publishedPath(path: string): string {
  return path.replace(/index\.html\/?$|\.html\/?$/, '');
}

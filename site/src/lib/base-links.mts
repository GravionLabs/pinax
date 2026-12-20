/** The parts of the Markdown tree (mdast) that the plugin reads and changes. */
export interface MarkdownNode {
  type: string;
  url?: string;
  children?: MarkdownNode[];
}

/** The parts of the file (vfile) that the plugin reads and changes. */
export interface MarkdownFile {
  data?: { astro?: { frontmatter?: Record<string, unknown> } };
}

/** A link from the site root (`/guide`) gets the `base`; every other link stays as it is. */
export function withBase(link: string, base: string): string {
  const prefix = base.replace(/\/$/, '');
  if (!link.startsWith('/') || link.startsWith('//') || link.startsWith(`${prefix}/`)) return link;
  return `${prefix}${link}`;
}

/**
 * The remark plugin: pages write `/guide`, the built site needs `/<repository>/guide`. It also does
 * this for the hero actions in the front matter, which starlight-links-validator reads from there.
 */
export function remarkBaseLinks({ base }: { base: string }) {
  const walk = (node: MarkdownNode) => {
    if ((node.type === 'link' || node.type === 'definition') && node.url) {
      node.url = withBase(node.url, base);
    }
    node.children?.forEach(walk);
  };
  return (tree: MarkdownNode, file: MarkdownFile) => {
    walk(tree);
    const frontmatter = file.data?.astro?.frontmatter;
    const hero = frontmatter?.['hero'] as { actions?: { link: string }[] } | undefined;
    if (!frontmatter || !hero?.actions) return;
    const actions = hero.actions.map((a) => ({ ...a, link: withBase(a.link, base) }));
    frontmatter['hero'] = { ...hero, actions };
  };
}

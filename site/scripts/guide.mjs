// Writes the guide page from the repository README before `dev` and `build`.
import { readFileSync, writeFileSync } from 'node:fs';

const repository = 'https://github.com/GravionLabs/pinax/blob/main/';
const readme = readFileSync(new URL('../../README.md', import.meta.url), 'utf8')
  // The front matter gives the title.
  .replace(/^# .*\n/, '')
  // A link to a repository file leads to GitHub.
  .replace(/\]\((?!https?:|#|\/)([^)]+)\)/g, `](${repository}$1)`);

writeFileSync(
  new URL('../src/content/docs/guide.md', import.meta.url),
  `---\ntitle: Guide\n---\n${readme}`,
);

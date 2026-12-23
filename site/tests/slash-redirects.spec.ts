import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, expect, test } from 'vitest';
import { writeSlashRedirects } from '../src/lib/slash-redirects.mts';

const site = 'https://example.test';
let dir: string;

beforeEach(async () => {
  dir = await mkdtemp(join(tmpdir(), 'slash-redirects-'));
  await mkdir(join(dir, 'guide'));
  for (const file of ['index.html', '404.html', 'install.html', 'guide/start.html', 'guide/index.html', 'robots.txt']) {
    await writeFile(join(dir, file), file);
  }
});
afterEach(() => rm(dir, { recursive: true }));

test('each page gets a redirect to its address without the slash', async () => {
  expect(await writeSlashRedirects(dir, '/pinax/', site)).toEqual(['guide/start', 'install']);
  const page = await readFile(join(dir, 'install/index.html'), 'utf8');
  expect(page).toContain('content="0; url=/pinax/install"');
  expect(page).toContain('location.replace("/pinax/install" + location.search + location.hash)');
  expect(page).toContain('rel="canonical" href="https://example.test/pinax/install"');
  expect(await readFile(join(dir, 'guide/start/index.html'), 'utf8')).toContain('url=/pinax/guide/start"');
});

test('the pages themselves, the home page and the 404 page stay', async () => {
  await writeSlashRedirects(dir, '/', site);
  for (const file of ['index.html', '404.html', 'install.html', 'guide/index.html']) {
    expect(await readFile(join(dir, file), 'utf8')).toBe(file);
  }
  expect((await readdir(dir)).sort()).toEqual(['404.html', 'guide', 'index.html', 'install', 'install.html', 'robots.txt']);
  expect(await readFile(join(dir, 'install/index.html'), 'utf8')).toContain('url=/install"');
});

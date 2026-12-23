import { readdirSync, readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

const read = (path: string) => readFileSync(new URL(path, import.meta.url), 'utf8');

const main = read('../../crates/pinax-cli/src/main.rs');
const usage = /const USAGE: &str = "([^"]*)";/.exec(main)?.[1] ?? '';
const commands = read('../src/content/docs/commands.md');

describe('the command reference', () => {
  it('names each command and option of the usage of pinax', () => {
    const options = usage.match(/--[a-z-]+/g) ?? [];
    const names = [...usage.matchAll(/pinax ([a-z<][^[\n]*)/g)]
      .flatMap((line) => (line[1] ?? '').split('|'))
      .map((part) => part.trim().split(' ')[0] ?? '');
    expect(names).toContain('ready');
    expect(names).toContain('wrapper-status');
    for (const name of names) expect(commands).toContain(`pinax ${name}`);
    for (const option of options) expect(commands).toContain(option);
  });
});

describe('the sidebar', () => {
  it('lists every page but the start page', () => {
    const config = read('../astro.config.mjs');
    const pages = readdirSync(new URL('../src/content/docs/', import.meta.url))
      .filter((file) => /\.mdx?$/.test(file))
      .map((file) => file.replace(/\.mdx?$/, ''))
      .filter((page) => page !== 'index');
    expect(pages).toContain('commands');
    for (const page of pages) expect(config).toContain(`'${page}'`);
  });
});

describe('the start page', () => {
  it('has an example and a link for each interface', () => {
    const home = read('../src/content/docs/index.mdx');
    const tabs = home.split('<TabItem label="').slice(1);
    expect(tabs.map((tab) => tab.slice(0, tab.indexOf('"')))).toEqual([
      'CLI',
      'MCP server',
      'gh wrapper',
      'Report',
    ]);
    for (const tab of tabs) expect(tab).toMatch(/```sh\n(.*\n)+```[^]*See \[|```sh\n(.*\n)+```[^]*see \[/);
  });
});

import { readdirSync, readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

const read = (path: string) => readFileSync(new URL(path, import.meta.url), 'utf8');

// The help of every command; a Rust test keeps it equal to what pinax prints.
const help = read('../../crates/pinax-cli/tests/help.txt');
const commands = read('../src/content/docs/commands.md');

describe('the command reference', () => {
  it('names each command and option of the help of pinax', () => {
    const options = help.match(/--[a-z][a-z-]*/g) ?? [];
    // `$ pinax config get --help` names the command `config get`.
    const names = [...help.matchAll(/^\$ pinax (.+) --help\r?$/gm)].map((line) => line[1] ?? '');
    // `gh` has no help of its own.
    names.push('gh');
    expect(names).toContain('ready');
    expect(names).toContain('wrapper-status');
    expect(options).toContain('--max-age');
    for (const name of names) expect(commands).toContain(`pinax ${name}`);
    for (const option of options) expect(commands).toContain(option);
  });
});

describe('the library page', () => {
  it('shows the examples of the crate pinax, which cargo builds', () => {
    // A checkout on Windows may end lines with CRLF.
    const text = (path: string) => read(path).replaceAll('\r\n', '\n');
    // Every Rust block, whatever its indent and attributes: one without an example file fails too.
    const blocks = [...text('../src/content/docs/library.md').matchAll(/^ *```(?:rust|rs)\b.*\n([^]*?)^ *```$/gm)];
    // The examples in the order of their blocks on the page.
    const examples = ['ready', 'ready_across', 'list'].map((name) => text(`../../crates/pinax/examples/${name}.rs`));
    expect(blocks.map((block) => block[1])).toEqual(examples);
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

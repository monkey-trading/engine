// Tests scripts/check.mjs on small page sets: one set that passes and one set for each way a page can fail.
// Run from the site's directory: `node --test scripts/check.test.mjs`.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, mkdirSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const script = fileURLToPath(new URL('./check.mjs', import.meta.url));
const words = (count) => `${Array.from({ length: count }, () => 'word').join(' ')}.\n`;
const page = (count, front = 'title: A page\ndescription: What it covers.') => `---\n${front}\n---\n\n${words(count)}`;

// Writes the pages to a temporary directory, runs the check on them and returns its exit status and output.
function run(files) {
  const dir = mkdtempSync(join(tmpdir(), 'site-check-'));
  for (const [name, content] of Object.entries(files)) {
    const path = name === 'api.md' ? join(dir, name) : join(dir, 'pages', name);
    mkdirSync(dirname(path), { recursive: true });
    writeFileSync(path, content);
  }
  mkdirSync(join(dir, 'pages'), { recursive: true });
  const result = spawnSync('node', [script, join(dir, 'pages'), join(dir, 'api.md')], { encoding: 'utf8' });
  return { status: result.status, output: result.stdout };
}

test('a page that meets the style passes', () => {
  assert.equal(run({ 'a.md': page(320) }).status, 0);
});
test('a page without a description fails', () => {
  const result = run({ 'a.md': page(320, 'title: A page') });
  assert.equal(result.status, 1);
  assert.match(result.output, /a\.md: no description/);
});
test('a page without a title fails', () => {
  const result = run({ 'a.md': page(320, 'description: What it covers.') });
  assert.equal(result.status, 1);
  assert.match(result.output, /a\.md: no title/);
});
test('a topic page under 200 words fails and one at 200 passes', () => {
  assert.match(run({ 'a.md': page(199) }).output, /199 words of prose, under 200/);
  assert.equal(run({ 'a.md': page(200) }).status, 0);
});
test('a page over 500 words fails and one at 500 passes', () => {
  assert.match(run({ 'a.md': page(501) }).output, /501 words of prose, over 500/);
  assert.equal(run({ 'a.md': page(500) }).status, 0);
});
test('tables, code and headings are not counted as prose', () => {
  const extra = `\n## A heading with several words\n\n| a | b |\n|---|---|\n${'| word word word | x |\n'.repeat(5)}\n\`\`\`\n${'word '.repeat(50)}\n\`\`\`\n`;
  assert.match(run({ 'a.md': page(199) + extra }).output, /199 words of prose, under 200/);
});
test('the home page, the generated page and the stubs have no minimum, and any other page does', () => {
  const stubs = { 'index.md': page(5), 'how-it-works/launch-values.md': page(5), 'how-it-is-built/architecture.md': page(5) };
  assert.equal(run(stubs).status, 0);
  assert.equal(run({ ...stubs, 'how-it-works/other.md': page(5) }).status, 1);
});
test('an MDX page fails, and a written How it is built page needs its minimum', () => {
  assert.match(run({ 'a.mdx': page(320) }).output, /a\.mdx: write the page as Markdown/);
  assert.equal(run({ 'how-it-is-built/extra.md': page(5) }).status, 1);
});
test('list markers and tilde fences are handled when counting prose', () => {
  const items = Array.from({ length: 199 }, (_, i) => (i % 2 ? '- word' : `${i}. word`)).join('\n');
  assert.match(run({ 'a.md': `---\ntitle: A page\ndescription: What it covers.\n---\n\n${items}\n` }).output, /199 words of prose, under 200/);
  const fenced = `${page(199)}\n~~~\n${'word '.repeat(50)}\n~~~\n`;
  assert.match(run({ 'a.md': fenced }).output, /199 words of prose, under 200/);
});
test('a page whose title is an empty quoted value fails', () => {
  const result = run({ 'a.md': page(320, 'title: ""\ndescription: What it covers.') });
  assert.equal(result.status, 1);
  assert.match(result.output, /a\.md: no title/);
});

const apiReference = '## Every route\n\n| Method | Path | Purpose |\n|---|---|---|\n| GET | `/v1/a` | A |\n| POST | `/v1/a` | B |\n\n## Next\n';
const listing = '| GET | `/v1/a` | A |\n| POST | `/v1/a` | B |\n';
const api = (body) => ({ 'api.md': apiReference, 'reference/api/routes.md': page(320) + body });

test('API pages that list every route with its method pass', () => {
  assert.equal(run(api(listing)).status, 0);
});
test('a route listed with another method does not count', () => {
  const result = run(api('| GET | `/v1/a` | A |\n'));
  assert.equal(result.status, 1);
  assert.match(result.output, /no page lists POST \/v1\/a/);
});
test('a route table row that the API reference does not list fails', () => {
  const result = run(api(`${listing}| DELETE | \`/v1/b\` | B |\n`));
  assert.equal(result.status, 1);
  assert.match(result.output, /DELETE \/v1\/b is not a route/);
});

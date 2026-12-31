// Checks the pages against the style the site keeps. Each page has a title and a description in its front matter.
// Each page has at most 500 words of prose, and a topic page has at least 200. Tables, code blocks, headings and the
// front matter are not counted. When the site has API pages, they must also list every route of the API reference
// with its method.
// Run from the site's directory: `node scripts/check.mjs [pages directory] [API reference]`.
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { join, relative } from 'node:path';

const MAX_WORDS = 500;
const MIN_WORDS = 200;
const root = process.argv[2] ?? fileURLToPath(new URL('../src/content/docs', import.meta.url));
const apiReference = process.argv[3] ?? fileURLToPath(new URL('../../docs/api.md', import.meta.url));
// The home page, the generated page and the stubs of the section being written have no minimum.
const stubs = new Set([
  'how-it-is-built/architecture.md',
  'how-it-is-built/enclave-and-attestation.md',
  'how-it-is-built/public-log-and-checkpoints.md',
  'how-it-is-built/operator-rotation.md',
  'how-it-is-built/watchers-and-disputes.md',
  'how-it-is-built/post-quantum-signatures.md',
]);
const exempt = (name) => name === 'index.md' || name === 'how-it-works/launch-values.md' || stubs.has(name);

const pages = (directory) =>
  readdirSync(directory, { withFileTypes: true }).flatMap((entry) =>
    entry.isDirectory() ? pages(join(directory, entry.name)) : /\.mdx?$/.test(entry.name) ? [join(directory, entry.name)] : [],
  );

let failed = false;
const report = (message) => {
  console.log(message);
  failed = true;
};

for (const path of pages(root)) {
  const name = relative(root, path);
  if (name.endsWith('.mdx')) report(`${name}: write the page as Markdown, because the prose check reads only .md files`);
  const text = readFileSync(path, 'utf8');
  const match = text.match(/^---\n([\s\S]*?)\n---\n/);
  const front = match ? match[1] : '';
  for (const key of ['title', 'description']) {
    if (!new RegExp(`^${key}:\\s*(?!["']{2}\\s*$)\\S`, 'm').test(front)) report(`${name}: no ${key} in the front matter`);
  }
  let inCode = false;
  let words = 0;
  for (const line of text.slice(match ? match[0].length : 0).split('\n')) {
    if (/^\s*(```|~~~)/.test(line)) inCode = !inCode;
    else if (!inCode && !/^\s*\|/.test(line) && !/^#/.test(line) && !/^:::/.test(line)) words += line.replace(/^\s*>?\s*([-*+]|\d+\.)?\s*/, '').split(/\s+/).filter(Boolean).length;
  }
  if (words < MIN_WORDS && !exempt(name)) report(`${name}: ${words} words of prose, under ${MIN_WORDS}`);
  if (words > MAX_WORDS) report(`${name}: ${words} words of prose, over ${MAX_WORDS}`);
}
if (existsSync(join(root, 'reference/api'))) {
  const sections = readFileSync(apiReference, 'utf8').split('## Every route');
  if (sections.length < 2) throw new Error('The API reference has no "Every route" section');
  const table = sections[1].split('\n## ')[0];
  const routes = [...table.matchAll(/^\| ([A-Z]+) \| `([^`]+)` \|/gm)];
  const apiPages = pages(join(root, 'reference/api')).map((path) => readFileSync(path, 'utf8')).join('\n');
  for (const [, method, path] of routes) {
    if (!apiPages.includes(`| ${method} | \`${path}\``)) report(`reference/api: no page lists ${method} ${path} in a route table`);
  }
  const documented = new Set(routes.map(([, method, path]) => `${method} ${path}`));
  for (const [, method, path] of apiPages.matchAll(/^\| (GET|POST|PUT|PATCH|DELETE) \| `(\/[^`]+)` \|/gm)) {
    if (!documented.has(`${method} ${path}`)) report(`reference/api: ${method} ${path} is not a route of the API reference`);
  }
}
process.exit(failed ? 1 : 0);

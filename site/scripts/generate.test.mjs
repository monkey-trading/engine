// Tests scripts/generate.mjs on a small genesis: the values it writes and the checks that stop a bad genesis.
// Run from the site's directory: `node --test scripts/generate.test.mjs`.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const script = fileURLToPath(new URL('./generate.mjs', import.meta.url));
const genesis = (market = '', top = 'knock_outs = true') => `
[genesis]
${top}
[genesis.params]
profit_fee_bps = 1001
closeout_level_bps = 5000
profit_fee_curve = [{ hold_ms = 10000, fee_bps = 10000 }, { hold_ms = 900000, fee_bps = 1000 }]
volume_tiers = [
  { threshold = "0", day_divisor = 1, best_price_share_bps = 2500, max_resting_orders = 25, requests_per_second = 2 },
  { threshold = "25000000", day_divisor = 5, best_price_share_bps = 10000, max_resting_orders = 100, requests_per_second = 10, fee_discount_bps = 1500, margin_discount_bps = 1000 },
]
[[genesis.params.stress_levels]]
size_spread_multiplier_bps = 10000
min_spread_bps = 0
[[genesis.params.portfolio_grid.groups]]
name = "fx"
floor_share_bps = 7000
members = [{ market = 10 }]
[[genesis.markets]]
id = 10
symbol = "EUR-USD"
asset_class = "fx"
margin_tiers = [{ up_to = "5000000", bps = 50 }, { bps = 100 }]
spread_tiers = [{ up_to = "10000000", tenth_bps = 4 }, { tenth_bps = 8 }]
price_rules = { max_age_ms = 1000, max_divergence_bps = 5, min_sources = 1 }
sources = [{ name = "massive", product = "EUR-USD" }]
financing = { benchmark = "ESTR", markup_bps = 100, day_basis = 360 }
${market || 'guaranteed_stop = { premium_tenth_bps = 45 }'}
`;

// Writes the genesis to a temporary file, runs the generator on it and returns its exit status, page and errors.
function run(text) {
  const dir = mkdtempSync(join(tmpdir(), 'site-generate-'));
  writeFileSync(join(dir, 'genesis.toml'), text);
  const result = spawnSync('node', [script, join(dir, 'genesis.toml'), join(dir, 'page.md')], { encoding: 'utf8' });
  let page = '';
  try {
    page = readFileSync(join(dir, 'page.md'), 'utf8');
  } catch {}
  return { status: result.status, page, errors: result.stderr };
}

test('the page holds the converted rates, the rounded fees and the source counts', () => {
  const { status, page } = run(genesis());
  assert.equal(status, 0);
  assert.match(page, /\| EUR-USD \| Foreign exchange \| 0\.5% \| 200:1 \| 0\.4 bp up to \$10M \| ESTR plus or minus 1% \|/);
  assert.match(page, /\| EUR-USD \| Massive \| 1 of 1 \|/);
  assert.match(page, /\| 1 \| \$25M \(at most \$5M a day\) \| 100% \| 8\.51% \|/);
  assert.match(page, /Trading rules: profit fee/);
});
test('a genesis with no knock-outs or a market with no guaranteed stop stops the build', () => {
  assert.notEqual(run(genesis('', 'knock_outs = false')).status, 0);
  assert.notEqual(run(genesis('ignored = 1')).status, 0);
});
test('a market with an asset class or a source that has no label stops the build', () => {
  assert.match(run(genesis().replace('asset_class = "fx"', 'asset_class = "bond"')).errors, /No label for the asset class bond/);
  assert.match(run(genesis().replace('"massive"', '"somewhere"')).errors, /No label for the price source somewhere/);
});
test('a genesis whose markets quote at different ages or list no source stops the build', () => {
  const second = genesis().replace('max_age_ms = 1000', 'max_age_ms = 2000') + `
[[genesis.markets]]
id = 11
symbol = "GBP-USD"
asset_class = "fx"
margin_tiers = [{ bps = 50 }]
spread_tiers = [{ tenth_bps = 4 }]
price_rules = { max_age_ms = 1000, max_divergence_bps = 5, min_sources = 1 }
sources = [{ name = "massive", product = "GBP-USD" }]
financing = { benchmark = "SONIA", markup_bps = 100, day_basis = 365 }
guaranteed_stop = { premium_tenth_bps = 45 }
`;
  assert.match(run(second).errors, /different quote ages/);
  assert.match(run(genesis().replace('sources = [{ name = "massive", product = "EUR-USD" }]', 'sources = []')).errors, /lists no price source/);
});
test('a tier whose best price share takes a first band past the second band stops the build', () => {
  const broken = genesis()
    .replace('{ tenth_bps = 8 }', '{ up_to = "20000000", tenth_bps = 8 }, { tenth_bps = 16 }')
    .replace('best_price_share_bps = 10000', 'best_price_share_bps = 90000');
  assert.match(run(broken).errors, /past the second band/);
});
test('a tier that sets no day divisor stops the build', () => {
  assert.match(run(genesis().replace('day_divisor = 5, ', '')).errors, /sets no day_divisor/);
});

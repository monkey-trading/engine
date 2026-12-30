// Writes the launch values page from the production genesis, so that its figures are never retyped.
// Run from the site's directory: `node scripts/generate.mjs [genesis file] [output file]`.
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parse } from 'smol-toml';

const genesisPath = process.argv[2] ?? fileURLToPath(new URL('../../config/production-genesis.toml', import.meta.url));
const outPath =
  process.argv[3] ?? fileURLToPath(new URL('../src/content/docs/how-it-works/launch-values.md', import.meta.url));
const genesis = parse(readFileSync(genesisPath, 'utf8')).genesis;

const usd = (text) => {
  const value = BigInt(text);
  if (value >= 1_000_000n && value % 1_000_000n === 0n) return `$${value / 1_000_000n}M`;
  if (value >= 1_000n && value % 1_000n === 0n) return `$${value / 1_000n}k`;
  return `$${value}`;
};
// Writes basis points as a percentage with no trailing zeros.
const percent = (bps) => `${Number((bps / 100).toFixed(4))}%`;
// Writes tenths of a basis point as basis points.
const tenths = (tenth) => `${Number((tenth / 10).toFixed(1))}`;
const classNames = { crypto: 'Crypto', fx: 'Foreign exchange', index: 'Index', commodity: 'Commodity', equity: 'Share' };
const label = (table, key, what) => {
  if (!(key in table)) throw new Error(`No label for ${what} ${key}`);
  return table[key];
};
const names = (id) => {
  const market = genesis.markets.find((candidate) => candidate.id === id);
  if (!market) throw new Error(`An offset group names market ${id}, which is not listed`);
  return market.symbol;
};

// The display name of each source, by the name the listings give it.
const sourceNames = { coinbase: 'Coinbase', kraken: 'Kraken', massive: 'Massive', alpaca: 'Alpaca' };
if (genesis.knock_outs !== true) throw new Error('The page requires knock_outs = true in the genesis');
for (const market of genesis.markets) {
  if (!market.guaranteed_stop) throw new Error(`${market.symbol} offers no guaranteed stop, so it has no knock-outs`);
}
const ages = new Set(genesis.markets.map((market) => market.price_rules.max_age_ms));
if (ages.size !== 1) throw new Error('The markets set different quote ages, so the price sources text needs a column for it');
const [quoteAgeMs] = ages;
const sourceRows = genesis.markets.map((market) => {
  const sources = (market.sources ?? []).map((source) => label(sourceNames, source.name, 'the price source'));
  if (sources.length === 0) throw new Error(`${market.symbol} lists no price source`);
  return `| ${market.symbol} | ${sources.join(', ')} | ${market.price_rules.min_sources} of ${sources.length} |`;
});

// A tier's first spread band ends at its best price share of the listed first band's limit. The share never takes
// the band past the limit of the second band, so the page's claim holds only while no market breaks that.
for (const [index, tier] of genesis.params.volume_tiers.entries()) {
  for (const key of ['best_price_share_bps', 'day_divisor']) {
    if (tier[key] === undefined) throw new Error(`Volume tier ${index} sets no ${key}`);
  }
}
for (const market of genesis.markets) {
  const [first, second] = market.spread_tiers;
  for (const tier of genesis.params.volume_tiers) {
    const end = (BigInt(first.up_to ?? 0) * BigInt(tier.best_price_share_bps)) / 10000n;
    if (second?.up_to && end > BigInt(second.up_to)) {
      throw new Error(`${market.symbol}: a tier's best price share takes the first band past the second band`);
    }
  }
}
const rows = genesis.markets.map((market) => {
  const first = market.margin_tiers[0];
  const spread = market.spread_tiers[0];
  const bound = spread.up_to ? usd(spread.up_to) : 'any size';
  return `| ${market.symbol} | ${label(classNames, market.asset_class, 'the asset class')} | ${percent(first.bps)} | ${
    Number((10000 / first.bps).toFixed(1))
  }:1 | ${tenths(spread.tenth_bps)} bp up to ${bound} | ${market.financing.benchmark} plus or minus ${percent(market.financing.markup_bps)} |`;
});

const discount = (bps) => (bps ? percent(bps) : 'none');
const tiers = genesis.params.volume_tiers.map((tier, index) => {
  for (const key of ['max_resting_orders', 'requests_per_second', 'best_price_share_bps', 'day_divisor']) {
    if (tier[key] === undefined) throw new Error(`Volume tier ${index} sets no ${key}`);
  }
  // The engine rounds a discounted base fee up to a whole basis point.
  const base = Number(
    (BigInt(genesis.params.profit_fee_bps) * BigInt(10000 - (tier.fee_discount_bps ?? 0)) + 9999n) / 10000n,
  );
  const daily = BigInt(tier.threshold) / BigInt(tier.day_divisor);
  return `| ${index} | ${tier.threshold === '0' ? 'none' : `${usd(tier.threshold)} (at most ${usd(String(daily))} a day)`} | ${percent(
    tier.best_price_share_bps,
  )} | ${percent(base)} | ${tier.max_resting_orders} | ${tier.requests_per_second} | ${discount(
    tier.financing_discount_bps,
  )} | ${discount(tier.margin_discount_bps)} | ${discount(tier.emissions_boost_bps)} |`;
});

const seconds = (ms) =>
  ms % 60000 === 0 ? `${ms / 60000} ${ms === 60000 ? 'minute' : 'minutes'}` : `${ms / 1000} s`;
const stress = genesis.params.stress_levels.map(
  (level, index) => `| ${index} | ${level.size_spread_multiplier_bps / 10000} | ${level.min_spread_bps} bp |`,
);
const groupNames = { fx: 'Foreign exchange', metals: 'Metals', us_index: 'US indices' };
const groups = genesis.params.portfolio_grid.groups.map(
  (group) =>
    `| ${label(groupNames, group.name, 'the offset group')} | ${group.members.map((member) => names(member.market)).join(', ')} | ${percent(
      group.floor_share_bps,
    )} |`,
);

const page = `---
title: Launch values
description: The markets, margin, spreads, fees and tiers that apply at launch, generated from the launch settings.
---

This page lists the markets, margin, spreads, fees, tiers and price sources that apply at launch. A basis point (bp) is one hundredth of a percent.

## Markets

The table shows each underlying market's first margin band and first spread band. Both rise with the size of a position.

Financing is charged daily. A long position pays the yearly benchmark interest rate plus the financing markup. A short position receives the benchmark rate less the markup.

Each market also has a bull and a bear knock-out market. A knock-out is a position that closes at a level that you set when you open it. You pay its premium only if the price reaches that level. Its initial margin is the most that the position can lose before the level, plus the premium and a margin band of 0.01%. [Products](/how-it-works/products/) explains them.

| Market | Class | Margin, first band | Leverage, first band | Spread, first band (listed) | Financing rate, per year |
|---|---|---|---|---|---|
${rows.join('\n')}

## Price sources

A market has a price only while at least the number of sources shown have quoted within the last ${quoteAgeMs === 1000 ? 'second' : seconds(quoteAgeMs)}. The market must also be open, and its quotes must agree.

| Market | Price sources | Quotes required |
|---|---|---|
${sourceRows.join('\n')}

## Profit fee

On a winning trade, a share of the realised profit is charged as a fee. No fee is charged on a losing trade. The share depends on how long you held the position, and each tier has a base rate that applies after a longer hold. [Trading rules: profit fee](https://github.com/monkey-trading/engine/blob/main/docs/trading-rules.md#profit-fee) gives the exact charge. The base rate is **${percent(genesis.params.profit_fee_bps)}** before a tier discount.

## Close-out level

The close-out level is **${percent(genesis.params.closeout_level_bps)}** of your portfolio requirement. The portfolio requirement is the margin that your positions need after the credit for offsetting positions. Your equity is your cash plus your open profit or loss. Normally, the trading server starts closing positions when your equity falls below the close-out level. [Margin and close-outs](/how-it-works/margin-and-close-outs/) explains more.

## Volume tiers

Counted volume over the last 30 days sets your tier, and each day counts at most the amount shown. [Financing and volume tiers](/how-it-works/financing-and-volume-tiers/) explains which volume counts.

Your tier also moves the end of each market's first spread band. The best price share is the new end as a share of the listed first band. MONKEY is the reward token. Your weight is a measure of your realised trading losses in a reward period. It sets your share of that period's rewards. The emissions boost is a share added to your weight.

| Tier | Volume in 30 days | Best price share | Base profit fee | Working orders | Signed requests a second | Discount on the financing markup | Discount on the margin to open | Emissions boost |
|---|---|---|---|---|---|---|---|---|
${tiers.join('\n')}

## Stress levels

A higher stress level widens spreads. A market's stress level rises when any of these happens:

- Quotes from different sources diverge by more than a set limit.
- The price moves fast.
- The house's exposure nears its limit.
- The house loses money to its clients.

The house is the account that takes the other side of every trade.

At each level, the size spread from the Markets table is multiplied, and a trade's spread is normally widened by the amount shown.

| Level | Size spread multiplied by | Spread added to a fill |
|---|---|---|
${stress.join('\n')}

## Offset groups

Positions in the markets of a group can offset each other. [Margin and close-outs](/how-it-works/margin-and-close-outs/) explains how, and defines the matched margin.

| Group | Markets | Least share of the matched margin kept |
|---|---|---|
${groups.join('\n')}
`;
if (/NaN|undefined/.test(page)) throw new Error('A figure on the launch values page came out empty');
mkdirSync(dirname(outPath), { recursive: true });
writeFileSync(outPath, page);

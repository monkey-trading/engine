import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';

// The sidebar lists every page by its slug, so a page that is missing fails the build.
export default defineConfig({
  integrations: [
    starlight({
      title: 'Monkey Trading documentation',
      description: 'How to trade on Monkey Trading, how the protocol is built, and how to build on it.',
      pagination: false,
      sidebar: [
        {
          label: 'Introduction',
          items: [
            'introduction/what-it-is',
            'introduction/quick-start',
            'introduction/faq',
          ],
        },
        {
          label: 'How it works',
          items: [
            'how-it-works/trades-and-pricing',
            'how-it-works/spreads-and-fees',
            'how-it-works/financing-and-volume-tiers',
            'how-it-works/margin-and-close-outs',
            'how-it-works/products',
            'how-it-works/deposits-and-withdrawals',
            'how-it-works/session-keys',
            'how-it-works/monkey-and-staking',
            'how-it-works/senior-notes',
            'how-it-works/launch-values',
          ],
        },
        {
          label: 'How it is built',
          items: [
            'how-it-is-built/architecture',
            'how-it-is-built/enclave-and-attestation',
            'how-it-is-built/public-log-and-checkpoints',
            'how-it-is-built/operator-rotation',
            'how-it-is-built/watchers-and-disputes',
            'how-it-is-built/post-quantum-signatures',
          ],
        },
        {
          label: 'Developer reference: API',
          items: [
            'reference/api/overview',
            'reference/api/request-signing',
            'reference/api/admission-and-session-keys',
            'reference/api/signed-answers',
            'reference/api/signed-answers-v2',
            'reference/api/limits-and-refusals',
            'reference/api/markets-and-prices',
            'reference/api/status-and-benchmarks',
            'reference/api/accounts',
            'reference/api/history-and-proofs',
            'reference/api/placing-orders',
            'reference/api/advanced-orders',
            'reference/api/binary-options',
            'reference/api/sub-accounts',
            'reference/api/funding',
            'reference/api/withdrawals',
            'reference/api/monkey-and-exit',
            'reference/api/senior-notes',
            'reference/api/house-and-operator-reads',
            'reference/api/attestation-and-archive',
            'reference/api/stream',
            'reference/api/signed-frames',
            'reference/api/executable-quotes',
            'reference/api/operator-routes',
          ],
        },
      ],
    }),
  ],
});

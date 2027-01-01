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
          ],
        },
        {
          label: 'How it works',
          items: [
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
      ],
    }),
  ],
});

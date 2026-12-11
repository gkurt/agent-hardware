import { defineConfig } from 'astro/config';

// Served by GitHub Pages as a project site: https://gkurt.com/agent-hardware/
export default defineConfig({
  site: 'https://gkurt.com',
  base: '/agent-hardware',
  // unkernel loads its kernel (unkernel.wasm) from beside its entry, which Vite's dependency
  // prebundling would move away from it.
  vite: { optimizeDeps: { exclude: ['unkernel'] } },
  integrations: [
    {
      // The Open Graph card is a page of the dev server only, at /og. The site publishes the
      // picture of it, public/og.png, which scripts/og.ts takes.
      name: 'og-card',
      hooks: {
        'astro:config:setup': ({ command, injectRoute }) => {
          if (command === 'dev') injectRoute({ pattern: '/og', entrypoint: './src/og/card.astro' });
        },
      },
    },
  ],
});

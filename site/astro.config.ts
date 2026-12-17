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
      // Pages that only the dev server has. A script makes a file of each, and the site has neither page.
      name: 'dev-pages',
      hooks: {
        'astro:config:setup': ({ command, injectRoute }) => {
          if (command !== 'dev') return;
          // The Open Graph card. scripts/og.ts takes the picture of it, public/og.png.
          injectRoute({ pattern: '/og', entrypoint: './src/og/card.astro' });
          // The intro video. scripts/video.ts renders it: video/intro.mp4, and public/intro.webp for the README.
          injectRoute({ pattern: '/video', entrypoint: './src/video/intro.astro' });
          // The announcements: v0.5.0's network adapter, the gamepad models, and v0.6.0's Bluetooth. scripts/video.ts
          // renders them too.
          injectRoute({ pattern: '/video/network', entrypoint: './src/video/network.astro' });
          injectRoute({ pattern: '/video/gamepads', entrypoint: './src/video/gamepads.astro' });
          injectRoute({ pattern: '/video/bluetooth', entrypoint: './src/video/bluetooth.astro' });
        },
      },
    },
  ],
});

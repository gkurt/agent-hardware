import { defineConfig } from 'astro/config';

// Served by GitHub Pages as a project site: https://gkurt.com/agent-hardware/
export default defineConfig({
  site: 'https://gkurt.com',
  base: '/agent-hardware',
  // unkernel loads its kernel (unkernel.wasm) from beside its entry, which Vite's dependency
  // prebundling would move away from it.
  vite: { optimizeDeps: { exclude: ['unkernel'] } },
});

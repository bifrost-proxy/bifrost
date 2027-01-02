import { build, defineConfig, type Plugin } from 'vite';
import react from '@vitejs/plugin-react';
import { buildSync } from 'esbuild';
import { fileURLToPath } from 'node:url';

// Only trusted host code is bundled. Plugin sources never enter the Vite graph.
function pluginFrame() {
  const entry = fileURLToPath(new URL('./src/pages/Plugins/frame.ts', import.meta.url));
  return {
    name: 'plugin-frame',
    resolveId(id: string) {
      if (id === 'virtual:plugin-frame') return '\0plugin-frame';
    },
    load(this: {addWatchFile: (id:string)=>void}, id:string) {
      if (id !== '\0plugin-frame') return;
      this.addWatchFile(entry);
      const bundle = buildSync({
        entryPoints: [entry], write: false, bundle: true, minify: true,
        format: 'iife', platform: 'browser', define: {'process.env.NODE_ENV': '"production"'},
      });
      return 'export default ' + JSON.stringify(bundle.outputFiles[0].text);
    },
  };
}

// A separate graph prevents application routes from importing the admin
// bootstrap or preloading its vendor chunks. No plugin package enters either graph.
function businessBuild(): Plugin {
  return {
    name: 'business-build', apply: 'build',
    async closeBundle() {
      await build({
        configFile: false, publicDir: false, base: '/_bifrost/',
        plugins: [react(), pluginFrame(), {
          name: 'business-boundary',
          moduleParsed({id}) {
            if (id.includes('/node_modules/')) {
              if (/monaco-editor|@tauri-apps/.test(id)) this.error('Admin dependency in app: ' + id);
              return;
            }
            const file = id.split('/web/src/')[1];
            if (file && !/^(business\/|pages\/(Plugins|ViewPreview)\/|services\/clientId.ts$)/.test(file)) {
              this.error('Unexpected business dependency: ' + file);
            }
          },
        }],
        build: {emptyOutDir: false, assetsDir: 'app-assets', rollupOptions: {input: 'apps.html'}},
      });
    },
  };
}

const webPort = Number(process.env.WEB_PORT ?? 3000);
const defaultBackendPort = 9900;

const readArg = (key: string): string | undefined => {
  const prefixed = `${key}=`;
  const kv = process.argv.find((arg) => arg.startsWith(prefixed));
  if (kv) return kv.slice(prefixed.length);
  const idx = process.argv.indexOf(key);
  if (idx !== -1) return process.argv[idx + 1];
  return undefined;
};

const backendPort = (() => {
  const raw =
    readArg('--backend-port') ??
    readArg('--proxy-port') ??
    process.env.BACKEND_PORT ??
    process.env.PROXY_TARGET_PORT ??
    String(defaultBackendPort);

  const n = Number(raw);
  if (!Number.isFinite(n) || n <= 0) return defaultBackendPort;
  return n;
})();

const backendHttpTarget = `http://127.0.0.1:${backendPort}`;
const backendWsTarget = `ws://127.0.0.1:${backendPort}`;

export default defineConfig(({ mode }) => {
  const isDesktop = mode === 'desktop';

  return {
    plugins: [react(), pluginFrame(), !isDesktop && businessBuild(), !isDesktop && {
      name: 'business-dev-entry',
      configureServer(server) {
        server.middlewares.use((req, _res, next) => {
          if (req.url?.startsWith('/_bifrost/apps/')) req.url = '/_bifrost/apps.html';
          next();
        });
      },
    }],
    optimizeDeps: {
      include: ['monaco-editor'],
    },
    base: isDesktop ? './' : '/_bifrost/',
    build: {
      outDir: isDesktop ? 'dist-desktop' : 'dist',
      emptyOutDir: true,
    },
    define: {
      __BIFROST_DESKTOP__: JSON.stringify(isDesktop),
    },
    server: {
      host: '127.0.0.1',
      port: webPort,
      proxy: {
        '/_bifrost/api': {
          target: backendHttpTarget,
          changeOrigin: true,
          ws: true,
        },
        '/_bifrost/swagger': {
          target: backendHttpTarget,
          changeOrigin: true,
        },
        '/_bifrost/public': {
          target: backendHttpTarget,
          changeOrigin: true,
        },
        '/_bifrost/ws': {
          target: backendWsTarget,
          ws: true,
        },
      },
    },
  };
});

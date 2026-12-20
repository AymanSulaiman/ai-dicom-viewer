// Serves the built UI (frontend/dist) with the mocked core and the synthetic phantom CT, so the app can be
// opened in any browser for design reviews: `cd frontend && trunk build && cd ../e2e && node preview.mjs`.
import { createServer } from 'node:http';
import { readFileSync, existsSync } from 'node:fs';
import { gunzipSync } from 'node:zlib';
import { extname, join, normalize } from 'node:path';

const dist = new URL('../frontend/dist/', import.meta.url).pathname;
const port = Number(process.env.PORT || 1421);
const types = { '.html': 'text/html', '.js': 'text/javascript', '.wasm': 'application/wasm', '.css': 'text/css', '.json': 'application/json' };
const files = {
  '/mock-tauri.js': () => readFileSync(new URL('mock-tauri.js', import.meta.url)),
  '/__fixture/ct.json': () => readFileSync(new URL('fixtures/ct.json', import.meta.url)),
  '/__fixture/ct.i16': () => gunzipSync(readFileSync(new URL('fixtures/ct.i16.gz', import.meta.url))),
};

createServer((req, res) => {
  const path = new URL(req.url, 'http://x').pathname;
  if (files[path]) return res.writeHead(200, { 'content-type': types[extname(path)] || 'application/octet-stream' }).end(files[path]());
  const file = join(dist, normalize(path === '/' ? 'index.html' : path));
  if (!file.startsWith(dist) || !existsSync(file)) return res.writeHead(404).end();
  let body = readFileSync(file);
  if (file.endsWith('index.html')) body = body.toString().replace('<head>', '<head><script src="/mock-tauri.js"></script>');
  res.writeHead(200, { 'content-type': types[extname(file)] || 'application/octet-stream' }).end(body);
}).listen(port, '127.0.0.1', () => console.log(`DICOM Viewer preview (mock core, phantom CT): http://localhost:${port}`));

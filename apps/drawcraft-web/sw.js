/* DrawCraft offline shell.
 *
 * - Navigation and the WebAssembly bundle: network first, cached copy when offline, so the
 *   JS glue and the .wasm file are always from the same build while online.
 * - Icons and manifest: cache first. The two adapter scripts are network first, so they always
 *   match the WebAssembly they talk to.
 * - Never intercepts cross-origin requests (sync servers keep their own credentials).
 * Bump CACHE_VERSION on every release so old caches are removed.
 */
const CACHE_VERSION = 'drawcraft-shell-v7';
const PRECACHE = [
  './',
  'index.html',
  // The app itself: the first visit loads these before the worker controls the page, so without
  // precaching them a single visit is not enough to start offline.
  'drawcraft_app.js',
  'drawcraft_app_bg.wasm',
  'manifest.webmanifest',
  'storage_adapter.js',
  'audio_adapter.js',
  'icons/icon-192.png',
  'icons/icon-512.png',
  'icons/icon-maskable-512.png',
  'icons/apple-touch-icon-180.png',
  'icons/favicon-32.png',
];

self.addEventListener('install', (event) => {
  event.waitUntil(
    caches
      .open(CACHE_VERSION)
      // `reload` skips the browser's HTTP cache, which may still hold files of an older build.
      .then((cache) => cache.addAll(PRECACHE.map((path) => new Request(path, { cache: 'reload' }))))
      .then(() => self.skipWaiting())
  );
});

self.addEventListener('activate', (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) => Promise.all(keys.filter((k) => k !== CACHE_VERSION).map((k) => caches.delete(k))))
      .then(() => self.clients.claim())
  );
});

function isStaticAsset(url) {
  // The recognition models are 12 MB of data that changes only with a release, which also changes CACHE_VERSION: cache first.
  return /\/icons\/|\/models\/ocr\/|\/manifest\.webmanifest$/.test(url.pathname);
}

self.addEventListener('fetch', (event) => {
  const request = event.request;
  if (request.method !== 'GET') return;
  const url = new URL(request.url);
  if (url.origin !== self.location.origin) return;

  if (isStaticAsset(url)) {
    event.respondWith(
      caches.match(request).then((hit) => hit || fetch(request).then((res) => store(request, res)))
    );
    return;
  }

  // Everything else (index.html, drawcraft_app.js, drawcraft_app_bg.wasm): network first, and ask
  // the server even when the HTTP cache looks fresh. A stale script with a new .wasm file does
  // not start at all.
  event.respondWith(
    fetch(request, { cache: 'no-cache' })
      .then((res) => store(request, res))
      .catch(() =>
        caches.match(request).then((hit) => hit || (request.mode === 'navigate' ? caches.match('index.html') : Response.error()))
      )
  );
});

function store(request, response) {
  if (!response || !response.ok || response.type === 'opaque') return response;
  const copy = response.clone();
  caches.open(CACHE_VERSION).then((cache) => cache.put(request, copy)).catch(() => {});
  return response;
}

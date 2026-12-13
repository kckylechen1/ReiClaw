// The worker itself carries the only offline shell. No Cache Storage, API
// interception, request queue, credentials, or saved conversation snapshots.
const scope = new URL(self.registration.scope);

self.addEventListener('fetch', (event) => {
  const { request } = event;
  if (request.method !== 'GET' || request.mode !== 'navigate') return;
  const url = new URL(request.url);
  if (url.origin !== scope.origin || !url.pathname.startsWith(scope.pathname)) return;
  const route = url.pathname.slice(scope.pathname.length);
  if (!/^(?:agent(?:\/[^/]+)?|agents|pairing)?\/?$/.test(route)) return;

  // Keep real HTTP statuses (including 401 and 503) intact. Only a network
  // failure on a launch or chat navigation needs a local retry screen.
  event.respondWith(fetch(request).catch(() => new Response(`<!doctype html>
    <html lang="en"><meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    <title>ReiClaw is offline</title>
    <style>
      body{background:#0e1014;color:#eef5fe;font:1rem/1.6 system-ui;
           margin:0;min-height:100dvh;display:grid;place-items:center}
      main{max-width:22rem;padding:2rem}
      h1{font-size:1.4rem}p{color:#bfceda}
      a{display:inline-block;padding:.65rem 1.2rem;background:#8cecf9;
        color:#0e2137;font-weight:600;border-radius:.8rem;text-decoration:none}
    </style>
    <main><h1>ReiClaw is offline</h1>
    <p>Check your connection to the gateway. You can reopen this chat when it is reachable.</p>
    <a href="">Try again</a></main></html>`, {
    status: 503,
    headers: {
      'Content-Type': 'text/html; charset=utf-8',
      'Cache-Control': 'no-store',
      'Content-Security-Policy': "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'",
      'Referrer-Policy': 'no-referrer',
    },
  })));
});

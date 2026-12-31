// Shared JSDOM globals and a `@/`-aware jiti loader for component tests.
// Require this before React DOM so the client renderer sees the globals.
const path = require('node:path');
const { JSDOM } = require('jsdom');
const { createJiti } = require('jiti');

module.exports = function domHarness(html = '<body></body>') {
  const dom = new JSDOM(html, {
    url: 'https://reiclaw.test',
    pretendToBeVisual: true,
  });
  Object.assign(globalThis, {
    window: dom.window,
    document: dom.window.document,
    localStorage: dom.window.localStorage,
    IS_REACT_ACT_ENVIRONMENT: true,
  });
  const { createRoot } = require('react-dom/client');
  const jiti = createJiti(__filename, {
    jsx: { runtime: 'automatic' },
    alias: { '@': path.resolve(__dirname, '../src') },
  });
  return { dom, createRoot, jiti };
};

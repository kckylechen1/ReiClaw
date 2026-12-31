// Shared JSDOM globals and a `@/`-aware jiti loader for component tests.
// Require this before React DOM so the client renderer sees the globals.
const path = require('node:path');
const { JSDOM } = require('jsdom');
const { createJiti } = require('jiti');

module.exports = function domHarness(html = '<body></body>') {
  const dom = new JSDOM(html, { url: 'https://reiclaw.test', pretendToBeVisual: true });
  // jsdom lacks native <dialog> modal methods; polyfill showModal/close so
  // components using ModalDialog / DrawerDialog work in all component tests.
  if (dom.window.HTMLDialogElement) {
    if (typeof dom.window.HTMLDialogElement.prototype.showModal !== 'function') {
      dom.window.HTMLDialogElement.prototype.showModal = function showModal() {
        this.open = true;
      };
    }
    if (typeof dom.window.HTMLDialogElement.prototype.close !== 'function') {
      dom.window.HTMLDialogElement.prototype.close = function close() {
        this.open = false;
      };
    }
  }
  Object.assign(globalThis, {
    window: dom.window, document: dom.window.document,
    localStorage: dom.window.localStorage, IS_REACT_ACT_ENVIRONMENT: true,
  });
  const { createRoot } = require('react-dom/client');
  const jiti = createJiti(__filename, {
    jsx: { runtime: 'automatic' }, alias: { '@': path.resolve(__dirname, '../src') },
  });
  return { dom, createRoot, jiti };
};

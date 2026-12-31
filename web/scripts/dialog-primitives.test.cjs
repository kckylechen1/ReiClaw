const assert = require('node:assert/strict');
const { test } = require('node:test');
const React = require('react');
const { MemoryRouter } = require('react-router-dom');
const { dom, createRoot, jiti } = require('./dom-harness.cjs')();

const { ModalDialog, DrawerDialog, ConfirmDialog } = jiti('../src/components/ui/index.ts');
const AddEntityDialog = jiti('../src/components/sections/AddEntityDialog.tsx').default;
const Sidebar = jiti('../src/components/layout/Sidebar.tsx').default;

// Track showModal / close calls across tests.
let showModalCalls = 0;
let closeCalls = 0;
dom.window.HTMLDialogElement.prototype.showModal = function showModal() {
  showModalCalls += 1;
  this.open = true;
};
dom.window.HTMLDialogElement.prototype.close = function close() {
  closeCalls += 1;
  this.open = false;
};

const act = (fn) =>
  React.act(async () => {
    fn();
    await new Promise((resolve) => setImmediate(resolve));
  });

async function withRoot(run) {
  showModalCalls = 0;
  closeCalls = 0;
  document.body.style.overflow = '';
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  try {
    await run({ container, root });
  } finally {
    await act(() => root.unmount());
    container.remove();
    document.body.style.overflow = '';
  }
}

test('ModalDialog calls showModal, locks scroll, handles cancel, and restores focus', () =>
  withRoot(async ({ container, root }) => {
    function Harness() {
      const [open, setOpen] = React.useState(false);
      const preferredRef = React.useRef(null);
      return React.createElement(
        React.Fragment,
        null,
        React.createElement('button', { id: 'opener', onClick: () => setOpen(true) }, 'Open'),
        React.createElement(
          ModalDialog,
          {
            open,
            onClose: () => setOpen(false),
            'aria-labelledby': 'modal-title',
            initialFocusRef: preferredRef,
          },
          React.createElement('h2', { id: 'modal-title' }, 'Sample modal'),
          React.createElement('p', { id: 'body-copy' }, 'Body text'),
          React.createElement('button', { ref: preferredRef, id: 'preferred' }, 'Preferred'),
        ),
      );
    }

    await act(() => root.render(React.createElement(Harness)));
    const opener = container.querySelector('#opener');
    opener.focus();
    assert.equal(document.activeElement, opener);
    assert.equal(container.querySelector('dialog'), null);

    await act(() => opener.click());
    const dialog = container.querySelector('dialog');
    assert.ok(dialog, 'native <dialog> should be rendered');
    assert.equal(showModalCalls, 1);
    assert.equal(dialog.open, true);
    assert.equal(dialog.getAttribute('aria-labelledby'), 'modal-title');
    assert.equal(dialog.getAttribute('role'), null, 'rely on native <dialog> role');
    assert.equal(dialog.getAttribute('aria-modal'), null, 'rely on native showModal() state');
    assert.equal(document.body.style.overflow, 'hidden');
    assert.equal(document.activeElement, container.querySelector('#preferred'));

    // Clicking inside the panel must not close the dialog.
    await act(() => container.querySelector('#body-copy').click());
    assert.ok(container.querySelector('dialog'));

    // Pressing Escape fires native cancel event.
    let cancelPrevented = false;
    await act(() => {
      const ev = new window.Event('cancel', { cancelable: true });
      dialog.dispatchEvent(ev);
      cancelPrevented = ev.defaultPrevented;
    });
    assert.equal(cancelPrevented, true);
    assert.equal(closeCalls, 1);
    assert.equal(container.querySelector('dialog'), null);
    assert.equal(document.body.style.overflow, '');
    assert.equal(document.activeElement, opener);
  }));

test('ModalDialog closes on backdrop click but ignores drag-out from panel', () =>
  withRoot(async ({ container, root }) => {
    let closed = 0;
    await act(() =>
      root.render(
        React.createElement(
          ModalDialog,
          { open: true, onClose: () => { closed += 1; }, 'aria-label': 'Backdrop test' },
          React.createElement('p', { id: 'inner' }, 'Inside'),
        ),
      ),
    );
    const dialog = container.querySelector('dialog');
    const inner = container.querySelector('#inner');

    // Simulate mousedown inside panel, mouseup/click on dialog backdrop -> should NOT close.
    await act(() => {
      inner.dispatchEvent(new window.MouseEvent('mousedown', { bubbles: true }));
      dialog.dispatchEvent(new window.MouseEvent('click', { bubbles: true }));
    });
    assert.equal(closed, 0);

    // Direct backdrop click -> closes.
    await act(() => {
      dialog.dispatchEvent(new window.MouseEvent('mousedown', { bubbles: true }));
      dialog.dispatchEvent(new window.MouseEvent('click', { bubbles: true }));
    });
    assert.equal(closed, 1);
  }));

test('nested ModalDialogs keep body scroll locked until all dialogs close', () =>
  withRoot(async ({ root }) => {
    function Nested() {
      const [outer, setOuter] = React.useState(true);
      const [inner, setInner] = React.useState(true);
      return React.createElement(
        React.Fragment,
        null,
        React.createElement(
          ModalDialog,
          { open: outer, onClose: () => setOuter(false), 'aria-label': 'Outer' },
          React.createElement('button', { id: 'close-outer', onClick: () => setOuter(false) }, 'Close outer'),
        ),
        React.createElement(
          ModalDialog,
          { open: inner, onClose: () => setInner(false), 'aria-label': 'Inner' },
          React.createElement('button', { id: 'close-inner', onClick: () => setInner(false) }, 'Close inner'),
        ),
      );
    }

    await act(() => root.render(React.createElement(Nested)));
    assert.equal(document.body.style.overflow, 'hidden');

    await act(() => document.querySelector('#close-inner').click());
    assert.equal(document.body.style.overflow, 'hidden', 'scroll stays locked while outer is open');

    await act(() => document.querySelector('#close-outer').click());
    assert.equal(document.body.style.overflow, '', 'scroll unlocks when last dialog closes');
  }));

test('DrawerDialog renders left/right native <dialog> and restores focus on cancel', () =>
  withRoot(async ({ container, root }) => {
    function Harness() {
      const [open, setOpen] = React.useState(false);
      return React.createElement(
        React.Fragment,
        null,
        React.createElement('button', { id: 'menu-btn', onClick: () => setOpen(true) }, 'Menu'),
        React.createElement(
          DrawerDialog,
          { open, onClose: () => setOpen(false), side: 'left', 'aria-label': 'Nav drawer' },
          React.createElement('a', { href: '#home', id: 'nav-link' }, 'Home'),
        ),
      );
    }

    await act(() => root.render(React.createElement(Harness)));
    const trigger = container.querySelector('#menu-btn');
    trigger.focus();
    await act(() => trigger.click());

    const dialog = container.querySelector('dialog');
    assert.ok(dialog);
    assert.equal(showModalCalls, 1);
    assert.ok(dialog.classList.contains('pc-drawer--left'));
    assert.equal(dialog.getAttribute('aria-label'), 'Nav drawer');
    assert.equal(document.activeElement, container.querySelector('#nav-link'));

    await act(() => dialog.dispatchEvent(new window.Event('cancel', { cancelable: true })));
    assert.equal(container.querySelector('dialog'), null);
    assert.equal(document.activeElement, trigger);
  }));

test('ConfirmDialog wraps ModalDialog, focuses confirm button, and closes on cancel', () =>
  withRoot(async ({ container, root }) => {
    let confirmed = 0;
    function Harness() {
      const [open, setOpen] = React.useState(false);
      return React.createElement(
        React.Fragment,
        null,
        React.createElement('button', { id: 'trigger', onClick: () => setOpen(true) }, 'Delete'),
        React.createElement(ConfirmDialog, {
          open,
          title: 'Delete item?',
          message: 'This cannot be undone.',
          confirmLabel: 'Confirm delete',
          cancelLabel: 'Cancel',
          danger: true,
          onConfirm: () => {
            confirmed += 1;
            setOpen(false);
          },
          onClose: () => setOpen(false),
        }),
      );
    }

    await act(() => root.render(React.createElement(Harness)));
    const trigger = container.querySelector('#trigger');
    trigger.focus();
    await act(() => trigger.click());

    const dialog = container.querySelector('dialog');
    assert.ok(dialog);
    assert.equal(showModalCalls, 1);
    assert.ok(dialog.getAttribute('aria-labelledby'));
    assert.ok(dialog.getAttribute('aria-describedby'));
    assert.equal(document.activeElement.textContent, 'Confirm delete');

    await act(() => dialog.dispatchEvent(new window.Event('cancel', { cancelable: true })));
    assert.equal(confirmed, 0);
    assert.equal(container.querySelector('dialog'), null);
    assert.equal(document.activeElement, trigger);
  }));

test('AddEntityDialog uses native <dialog>, labels alias input, and marks errors role=alert', () =>
  withRoot(async ({ container, root }) => {
    const prevFetch = globalThis.fetch;
    globalThis.fetch = async () => Response.json({ keys: ['default'] });
    let closed = 0;
    try {
      await act(() =>
        root.render(
          React.createElement(AddEntityDialog, {
            section: { key: 'agents', label: 'Agents', shape: 'one_tier_alias_map', help: '' },
            onClose: () => { closed += 1; },
            onCreated: () => {},
          }),
        ),
      );
      const dialog = container.querySelector('dialog');
      assert.ok(dialog);
      assert.equal(showModalCalls, 1);
      const titleId = dialog.getAttribute('aria-labelledby');
      assert.ok(titleId);
      assert.ok(document.getElementById(titleId));

      const input = dialog.querySelector('input[type="text"]');
      assert.ok(input && input.id, 'alias input should have an id');
      const label = dialog.querySelector(`label[for="${input.id}"]`);
      assert.ok(label, 'alias input should have an associated <label>');

      // Enter an invalid alias to verify role="alert" on error output.
      await act(() => {
        Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value').set.call(input, 'BAD-ALIAS!');
        input.dispatchEvent(new window.Event('input', { bubbles: true }));
      });
      const addBtn = [...dialog.querySelectorAll('button')].find((b) => b.textContent === 'Add');
      await act(() => addBtn.click());
      const alert = dialog.querySelector('[role="alert"]');
      assert.ok(alert, 'validation error must have role="alert"');

      // Escape (cancel) closes the dialog.
      await act(() => dialog.dispatchEvent(new window.Event('cancel', { cancelable: true })));
      assert.equal(closed, 1);
    } finally {
      globalThis.fetch = prevFetch;
    }
  }));

test('Sidebar mobile drawer opens via native DrawerDialog and closes on cancel', () =>
  withRoot(async ({ container, root }) => {
    const prevFetch = globalThis.fetch;
    globalThis.fetch = async () => Response.json({ version: '1.0.0' });
    let closed = 0;
    try {
      await act(() =>
        root.render(
          React.createElement(
            MemoryRouter,
            null,
            React.createElement(Sidebar, { open: true, onClose: () => { closed += 1; } }),
          ),
        ),
      );
      const dialog = container.querySelector('dialog');
      assert.ok(dialog, 'mobile drawer should render a native <dialog>');
      assert.equal(showModalCalls, 1);
      assert.ok(dialog.getAttribute('aria-label'));
      assert.ok(dialog.classList.contains('pc-drawer--left'));

      await act(() => dialog.dispatchEvent(new window.Event('cancel', { cancelable: true })));
      assert.equal(closed, 1);
    } finally {
      globalThis.fetch = prevFetch;
    }
  }));

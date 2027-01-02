const assert = require('node:assert/strict');
const { test } = require('node:test');
const React = require('react');
const { act } = React;
const { createRoot, jiti } = require('./dom-harness.cjs')();
const { MemoryRouter, useLocation } = require('react-router-dom');

const { ConfirmDialog } = jiti('../src/components/ui/ConfirmDialog.tsx');
const { SettingsModal } = jiti('../src/components/SettingsModal.tsx');
const CommandPalette = jiti('../src/components/CommandPalette.tsx').default;

// JSDOM does not compute layout, so offsetParent is always null unless defined.
// Mirror browser visibility semantics so `filterVisible: true` exercises real
// visible/hidden filtering.
Object.defineProperty(window.HTMLElement.prototype, 'offsetParent', {
  configurable: true,
  get() {
    let cur = this;
    while (cur && cur !== document.body) {
      if (cur.hidden || cur.style?.display === 'none') return null;
      cur = cur.parentElement;
    }
    return this.isConnected ? document.body : null;
  },
});

if (!window.HTMLElement.prototype.scrollIntoView) {
  window.HTMLElement.prototype.scrollIntoView = () => {};
}

// CommandPalette lazily loads config search items via fetch; return empty data.
globalThis.fetch = async () => new Response(JSON.stringify({ sections: [] }), {
  status: 200,
  headers: { 'content-type': 'application/json' },
});

const flush = () => act(async () => {
  await new Promise((resolve) => setTimeout(resolve, 10));
});

function pressWindowKey(key, extra = {}) {
  const event = new window.KeyboardEvent('keydown', {
    key,
    bubbles: true,
    cancelable: true,
    ...extra,
  });
  act(() => {
    window.dispatchEvent(event);
  });
  return event;
}

function mountWithTrigger() {
  const host = document.body.appendChild(document.createElement('div'));
  const trigger = document.createElement('button');
  trigger.type = 'button';
  trigger.textContent = 'Open modal';
  document.body.appendChild(trigger);
  trigger.focus();
  const root = createRoot(host);
  return {
    host,
    trigger,
    root,
    async cleanup() {
      await act(async () => root.unmount());
      host.remove();
      trigger.remove();
    },
  };
}

test('ConfirmDialog: initial focus, Tab wrap, Escape with preventDefault, backdrop click, and focus restore', async () => {
  const { host, trigger, root, cleanup } = mountWithTrigger();
  let open = true;
  let closes = 0;

  const render = () => act(async () => {
    root.render(React.createElement(ConfirmDialog, {
      open,
      title: 'Delete item?',
      message: 'This cannot be undone.',
      confirmLabel: 'Delete',
      cancelLabel: 'Cancel',
      onConfirm: () => {},
      onClose: () => {
        closes += 1;
        open = false;
      },
    }));
  });

  try {
    assert.equal(document.activeElement, trigger);
    await render();

    const buttons = [...host.querySelectorAll('button')];
    assert.equal(buttons.length, 2);
    const [cancelBtn, confirmBtn] = buttons;
    // Initial focus lands on the confirm (last) button.
    assert.equal(document.activeElement, confirmBtn);

    // Tab from last wraps to first.
    const tabEvt = pressWindowKey('Tab');
    assert.equal(tabEvt.defaultPrevented, true);
    assert.equal(document.activeElement, cancelBtn);

    // Shift+Tab from first wraps to last.
    const shiftTabEvt = pressWindowKey('Tab', { shiftKey: true });
    assert.equal(shiftTabEvt.defaultPrevented, true);
    assert.equal(document.activeElement, confirmBtn);

    // Clicking inside the panel does not close.
    await act(async () => {
      host.querySelector('h2').click();
    });
    assert.equal(closes, 0);

    // Escape calls onClose with preventDefault and restores focus on close.
    const escEvt = pressWindowKey('Escape');
    assert.equal(escEvt.defaultPrevented, true);
    assert.equal(closes, 1);
    await render();
    assert.equal(document.activeElement, trigger);

    // Reopen and close via backdrop click.
    open = true;
    await render();
    assert.equal(document.activeElement, host.querySelectorAll('button')[1]);
    await act(async () => {
      host.querySelector('[role="dialog"]').click();
    });
    assert.equal(closes, 2);
    await render();
    assert.equal(document.activeElement, trigger);
  } finally {
    await cleanup();
  }
});

test('SettingsModal: initial focus, visible-only Tab wrap, Escape bubbling, backdrop click, and focus restore', async () => {
  const { host, trigger, root, cleanup } = mountWithTrigger();
  let open = true;
  let closes = 0;

  const render = () => act(async () => {
    root.render(React.createElement(SettingsModal, {
      open,
      onClose: () => {
        closes += 1;
        open = false;
      },
    }));
  });

  try {
    assert.equal(document.activeElement, trigger);
    await render();

    const dialog = host.querySelector('[role="dialog"]');
    const buttons = [...dialog.querySelectorAll('button:not([disabled])')];
    assert.ok(buttons.length >= 2);
    const firstBtn = buttons[0];
    const lastVisibleBtn = buttons[buttons.length - 1];

    // Initial focus lands on the first focusable control (close button).
    assert.equal(document.activeElement, firstBtn);

    // Append a hidden button at the end of the panel to verify filterVisible skips it.
    const panel = firstBtn.closest('div.relative');
    const hiddenBtn = document.createElement('button');
    hiddenBtn.style.display = 'none';
    panel.appendChild(hiddenBtn);

    // Shift+Tab from first wraps to last *visible* button (skipping hiddenBtn).
    const shiftTabEvt = pressWindowKey('Tab', { shiftKey: true });
    assert.equal(shiftTabEvt.defaultPrevented, true);
    assert.equal(document.activeElement, lastVisibleBtn);

    // Tab from last visible button wraps back to first.
    const tabEvt = pressWindowKey('Tab');
    assert.equal(tabEvt.defaultPrevented, true);
    assert.equal(document.activeElement, firstBtn);

    // Escape closes without preventDefault (preserving Escape bubbling).
    const escEvt = pressWindowKey('Escape');
    assert.equal(escEvt.defaultPrevented, false);
    assert.equal(closes, 1);
    await render();
    assert.equal(document.activeElement, trigger);

    // Reopen and close via backdrop click.
    open = true;
    await render();
    assert.equal(document.activeElement, host.querySelector('[role="dialog"] button'));
    await act(async () => {
      host.querySelector('[role="dialog"]').click();
    });
    assert.equal(closes, 2);
    await render();
    assert.equal(document.activeElement, trigger);
  } finally {
    await cleanup();
  }
});

test('CommandPalette: input focus, Tab wrap, Escape, backdrop click, arrow/Enter nav, and focus restore', async () => {
  const { host, trigger, root, cleanup } = mountWithTrigger();
  let open = true;
  let closes = 0;
  let currentPath = '/';

  function LocationSpy() {
    currentPath = useLocation().pathname;
    return null;
  }

  const render = () => act(async () => {
    root.render(
      React.createElement(
        MemoryRouter,
        { initialEntries: [currentPath] },
        React.createElement(LocationSpy),
        React.createElement(CommandPalette, {
          open,
          onClose: () => {
            closes += 1;
            open = false;
          },
          onOpenSettings: () => {},
        }),
      ),
    );
  });

  try {
    assert.equal(document.activeElement, trigger);
    await render();
    await flush();

    const dialog = host.querySelector('[role="dialog"]');
    const input = dialog.querySelector('input');
    const options = [...dialog.querySelectorAll('button[role="option"]')];
    assert.ok(input);
    assert.ok(options.length >= 2);
    const lastOption = options[options.length - 1];

    // Deferred initial focus lands on the search input.
    assert.equal(document.activeElement, input);

    // Shift+Tab from input wraps to last option.
    const shiftTabEvt = pressWindowKey('Tab', { shiftKey: true });
    assert.equal(shiftTabEvt.defaultPrevented, true);
    assert.equal(document.activeElement, lastOption);

    // Tab from last option wraps back to input.
    const tabEvt = pressWindowKey('Tab');
    assert.equal(tabEvt.defaultPrevented, true);
    assert.equal(document.activeElement, input);

    // ArrowDown and ArrowUp keep working in onKeyDown.
    assert.equal(options[0].getAttribute('aria-selected'), 'true');
    await act(async () => {
      input.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
    });
    assert.equal(options[1].getAttribute('aria-selected'), 'true');
    await act(async () => {
      input.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true, cancelable: true }));
    });
    assert.equal(options[0].getAttribute('aria-selected'), 'true');

    // Escape closes with preventDefault and restores focus to trigger.
    const escEvt = pressWindowKey('Escape');
    assert.equal(escEvt.defaultPrevented, true);
    assert.equal(closes, 1);
    await render();
    assert.equal(document.activeElement, trigger);

    // Reopen and close via backdrop button click.
    open = true;
    await render();
    await flush();
    assert.equal(document.activeElement, host.querySelector('[role="dialog"] input'));
    await act(async () => {
      host.querySelector('button[tabindex="-1"]').click();
    });
    assert.equal(closes, 2);
    await render();
    assert.equal(document.activeElement, trigger);

    // Reopen, move down to second destination (/review), press Enter -> navigates & closes.
    open = true;
    await render();
    await flush();
    const reopenedInput = host.querySelector('[role="dialog"] input');
    await act(async () => {
      reopenedInput.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
    });
    await act(async () => {
      reopenedInput.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    });
    assert.equal(closes, 3);
    await render();
    assert.equal(currentPath, '/review');
    assert.equal(document.activeElement, trigger);
  } finally {
    await cleanup();
  }
});

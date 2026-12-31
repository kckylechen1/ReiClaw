const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { test } = require('node:test');

const WEB_ROOT = path.resolve(__dirname, '..');
const THEMES_PATH = path.join(WEB_ROOT, 'src', 'contexts', 'themes.json');
const THEME_CTX_PATH = path.join(WEB_ROOT, 'src', 'contexts', 'ThemeContext.tsx');
const INDEX_CSS_PATH = path.join(WEB_ROOT, 'src', 'index.css');

const NORMAL_TEXT_AA = 4.5;
const LARGE_TEXT_AA = 3.0;

function parseColor(value) {
  const trimmed = value.trim();
  if (trimmed.startsWith('#')) {
    let hex = trimmed.slice(1);
    if (hex.length === 3) {
      hex = hex.split('').map((c) => c + c).join('');
    }
    assert.equal(hex.length, 6, `Expected 6-digit hex color, got: ${value}`);
    return {
      r: parseInt(hex.slice(0, 2), 16),
      g: parseInt(hex.slice(2, 4), 16),
      b: parseInt(hex.slice(4, 6), 16),
      a: 1,
    };
  }
  const rgbaMatch = trimmed.match(
    /^rgba?\(\s*(\d+(?:\.\d+)?)\s*,\s*(\d+(?:\.\d+)?)\s*,\s*(\d+(?:\.\d+)?)(?:\s*,\s*(\d+(?:\.\d+)?))?\s*\)$/i,
  );
  if (rgbaMatch) {
    return {
      r: Number(rgbaMatch[1]),
      g: Number(rgbaMatch[2]),
      b: Number(rgbaMatch[3]),
      a: rgbaMatch[4] !== undefined ? Number(rgbaMatch[4]) : 1,
    };
  }
  throw new Error(`Unsupported color format: ${value}`);
}

function relativeLuminance({ r, g, b }) {
  const channel = (v) => {
    const s = v / 255;
    return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
  };
  return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b);
}

function compositeOver(fg, bg) {
  const alpha = fg.a;
  return {
    r: fg.r * alpha + bg.r * (1 - alpha),
    g: fg.g * alpha + bg.g * (1 - alpha),
    b: fg.b * alpha + bg.b * (1 - alpha),
    a: 1,
  };
}

function contrastRatio(fgColor, bgColor) {
  const bg = typeof bgColor === 'string' ? parseColor(bgColor) : bgColor;
  const fg = typeof fgColor === 'string' ? parseColor(fgColor) : fgColor;
  const resolvedFg = fg.a < 1 ? compositeOver(fg, bg) : fg;
  const l1 = relativeLuminance(resolvedFg);
  const l2 = relativeLuminance(bg);
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}

function extractCssBlockVars(css, selector) {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const re = new RegExp(`${escaped}\\s*\\{([\\s\\S]*?)\\}`, 'm');
  const match = css.match(re);
  assert.ok(match, `Could not find CSS block for selector "${selector}" in index.css`);
  const vars = {};
  const varRe = /(--[a-z0-9-]+)\s*:\s*([^;]+);/gi;
  for (const m of match[1].matchAll(varRe)) {
    vars[m[1]] = m[2].trim();
  }
  return vars;
}

function extractAccentsFromThemeContext(source) {
  const blockMatch = source.match(
    /export\s+const\s+accents\s*:\s*Record<AccentColor,\s*Record<string,\s*string>>\s*=\s*\{([\s\S]*?)\n\};/,
  );
  assert.ok(blockMatch, 'Could not find exported accents map in ThemeContext.tsx');
  const accents = {};
  const entryRe = /(\w+)\s*:\s*\{([\s\S]*?)\}/g;
  for (const m of blockMatch[1].matchAll(entryRe)) {
    const name = m[1];
    const vars = {};
    for (const vm of m[2].matchAll(/'(--[a-z0-9-]+)'\s*:\s*'([^']+)'/g)) {
      vars[vm[1]] = vm[2];
    }
    accents[name] = vars;
  }
  return accents;
}

const themes = JSON.parse(fs.readFileSync(THEMES_PATH, 'utf8'));
const indexCss = fs.readFileSync(INDEX_CSS_PATH, 'utf8');
const themeCtxSource = fs.readFileSync(THEME_CTX_PATH, 'utf8');

test('all 40 theme palettes in themes.json pass WCAG 2.2 SC 1.4.3 (4.5:1) for text tokens', () => {
  assert.equal(themes.length, 40, `Expected 40 themes in themes.json, found ${themes.length}`);
  const bgKeys = ['--pc-bg-base', '--pc-bg-surface', '--pc-bg-elevated', '--pc-bg-input'];
  const textKeys = ['--pc-text-primary', '--pc-text-secondary', '--pc-text-muted', '--pc-text-faint'];
  const failures = [];

  for (const theme of themes) {
    for (const textKey of textKeys) {
      const fg = theme.vars[textKey];
      assert.ok(fg, `${theme.id} missing ${textKey}`);
      for (const bgKey of bgKeys) {
        const bg = theme.vars[bgKey];
        assert.ok(bg, `${theme.id} missing ${bgKey}`);
        const ratio = contrastRatio(fg, bg);
        if (ratio < NORMAL_TEXT_AA) {
          failures.push(
            `${theme.id} (${theme.scheme}): ${textKey} (${fg}) on ${bgKey} (${bg}) = ${ratio.toFixed(2)}:1 (< ${NORMAL_TEXT_AA}:1)`,
          );
        }
      }
    }
  }

  assert.deepEqual(failures, [], `Theme text contrast failures:\n${failures.join('\n')}`);
});

test('all 6 accents in ThemeContext.tsx pass 4.5:1 contrast with --pc-accent-fg', () => {
  const accents = extractAccentsFromThemeContext(themeCtxSource);
  const expectedAccents = ['cyan', 'violet', 'emerald', 'amber', 'rose', 'blue'];
  assert.deepEqual(Object.keys(accents).sort(), expectedAccents.sort());

  const failures = [];
  for (const [name, vars] of Object.entries(accents)) {
    const fg = vars['--pc-accent-fg'];
    assert.ok(fg, `Accent "${name}" is missing --pc-accent-fg`);
    for (const bgKey of ['--pc-accent', '--pc-accent-light']) {
      const bg = vars[bgKey];
      assert.ok(bg, `Accent "${name}" is missing ${bgKey}`);
      const ratio = contrastRatio(fg, bg);
      if (ratio < NORMAL_TEXT_AA) {
        failures.push(
          `Accent ${name}: --pc-accent-fg (${fg}) on ${bgKey} (${bg}) = ${ratio.toFixed(2)}:1 (< ${NORMAL_TEXT_AA}:1)`,
        );
      }
    }
  }

  assert.deepEqual(failures, [], `Accent contrast failures:\n${failures.join('\n')}`);
});

test('index.css :root fallback tokens and button rules meet WCAG 2.2 SC 1.4.3', () => {
  const rootVars = extractCssBlockVars(indexCss, ':root');
  const bgKeys = ['--pc-bg-base', '--pc-bg-surface', '--pc-bg-elevated', '--pc-bg-input'];
  for (const textKey of ['--pc-text-primary', '--pc-text-secondary', '--pc-text-muted', '--pc-text-faint']) {
    for (const bgKey of bgKeys) {
      const ratio = contrastRatio(rootVars[textKey], rootVars[bgKey]);
      assert.ok(
        ratio >= NORMAL_TEXT_AA,
        `:root ${textKey} (${rootVars[textKey]}) on ${bgKey} (${rootVars[bgKey]}) = ${ratio.toFixed(2)}:1 (< ${NORMAL_TEXT_AA}:1)`,
      );
    }
  }

  assert.ok(rootVars['--pc-accent-fg'], ':root missing --pc-accent-fg');
  assert.ok(
    contrastRatio(rootVars['--pc-accent-fg'], rootVars['--pc-accent']) >= NORMAL_TEXT_AA,
    ':root --pc-accent-fg fails 4.5:1 on --pc-accent',
  );

  for (const cls of ['.btn-electric', '.btn-primary']) {
    const escaped = cls.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const m = indexCss.match(new RegExp(`${escaped}\\s*\\{([\\s\\S]*?)\\}`, 'm'));
    assert.ok(m, `Missing ${cls} rule in index.css`);
    assert.match(m[1], /color\s*:\s*var\(--pc-accent-fg\)/, `${cls} must use color: var(--pc-accent-fg)`);
  }
});

test('scheme-aware status tokens in index.css pass 4.5:1 (G18) and 3:1 (G145) across all 40 themes', () => {
  const darkVars = extractCssBlockVars(indexCss, ':root');
  const lightVars = extractCssBlockVars(indexCss, ':root[data-scheme="light"]');
  const statusKinds = ['success', 'warning', 'error', 'info'];
  const bgKeys = ['--pc-bg-base', '--pc-bg-surface', '--pc-bg-elevated', '--pc-bg-input'];
  const failures = [];

  for (const scheme of ['dark', 'light']) {
    const schemeVars = scheme === 'dark' ? darkVars : lightVars;
    const schemeThemes = themes.filter((t) => t.scheme === scheme);
    assert.ok(schemeThemes.length > 0, `No themes found for scheme ${scheme}`);

    for (const kind of statusKinds) {
      const fgHex = schemeVars[`--pc-status-${kind}-fg`];
      const bgVal = schemeVars[`--pc-status-${kind}-bg`];
      assert.ok(fgHex, `${scheme} missing --pc-status-${kind}-fg`);
      assert.ok(bgVal, `${scheme} missing --pc-status-${kind}-bg`);

      const fg = parseColor(fgHex);
      const statusBg = parseColor(bgVal);

      for (const theme of schemeThemes) {
        // Direct status text on theme backgrounds (e.g. StatCard values & inline alerts)
        for (const bgKey of bgKeys) {
          const ratio = contrastRatio(fg, theme.vars[bgKey]);
          if (ratio < NORMAL_TEXT_AA || ratio < LARGE_TEXT_AA) {
            failures.push(
              `${theme.id} (${scheme}): --pc-status-${kind}-fg (${fgHex}) on ${bgKey} (${theme.vars[bgKey]}) = ${ratio.toFixed(2)}:1 (< ${NORMAL_TEXT_AA}:1)`,
            );
          }
        }
        // Status text on tinted status surface composited over base and surface (e.g. Badge, Button danger)
        for (const parentKey of ['--pc-bg-base', '--pc-bg-surface']) {
          const parentBg = parseColor(theme.vars[parentKey]);
          const effectiveBg = statusBg.a < 1 ? compositeOver(statusBg, parentBg) : statusBg;
          const ratio = contrastRatio(fg, effectiveBg);
          if (ratio < NORMAL_TEXT_AA) {
            failures.push(
              `${theme.id} (${scheme}): --pc-status-${kind}-fg (${fgHex}) on --pc-status-${kind}-bg (${bgVal}) over ${parentKey} = ${ratio.toFixed(2)}:1 (< ${NORMAL_TEXT_AA}:1)`,
            );
          }
        }
      }
    }
  }

  assert.deepEqual(failures, [], `Status token contrast failures:\n${failures.join('\n')}`);
});

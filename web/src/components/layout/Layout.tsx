import { useState, useEffect, useRef } from 'react';
import { Outlet, useLocation } from 'react-router-dom';
import { Menu } from 'lucide-react';
import Sidebar from '@/components/layout/Sidebar';
import Header from '@/components/layout/Header';
import ReloadBanner from '@/components/layout/ReloadBanner';
import UnsavedChangesBanner from '@/components/layout/UnsavedChangesBanner';
import CommandPalette, { useCommandPalette } from '@/components/CommandPalette';
import { ErrorBoundary } from '@/App';
import { SettingsModal } from '@/components/SettingsModal';
import { t } from '@/lib/i18n';

// First-path-segment → i18n title key, so the browser tab/history/bookmark
// reflects the current page instead of a constant "ReiClaw".
const TITLE_KEYS: Record<string, string> = {
  agents: 'nav.agents',
  review: 'nav.review',
  config: 'nav.config',
  setup: 'nav.config',
  tools: 'nav.tools',
  skills: 'nav.skills',
  integrations: 'nav.integrations',
  cron: 'nav.cron',
  logs: 'nav.logs',
  doctor: 'nav.doctor',
  pairing: 'nav.pairing',
  canvas: 'nav.canvas',
  'acp-console': 'nav.acp',
  quickstart: 'nav.quickstart',
  memory: 'nav.memory',
};

export const PHONE_CHAT_MEDIA =
  '(max-width: 767px), (max-width: 1023px) and (max-height: 499px)';

export default function Layout() {
  const { pathname } = useLocation();
  const { open: paletteOpen, openPalette, closePalette } = useCommandPalette();
  const [sidebarOpen, setSidebarOpen] = useState(false);
  const isChat = pathname.startsWith('/agent/');
  const [phoneSize, setPhoneSize] = useState(
    () => window.matchMedia(PHONE_CHAT_MEDIA).matches,
  );
  const phone = isChat && phoneSize;
  const [settingsOpen, setSettingsOpen] = useState(false);
  const viewportRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const media = window.matchMedia(PHONE_CHAT_MEDIA);
    const update = () => setPhoneSize(media.matches);
    media.addEventListener('change', update);
    update();
    return () => media.removeEventListener('change', update);
  }, []);

  // The keyboard can shrink or pan the visual viewport without resizing CSS
  // viewport units. Follow its bounds at normal zoom.
  useEffect(() => {
    const viewport = window.visualViewport;
    const shell = viewportRef.current;
    if (!phone || !viewport || !shell) return;
    const update = () => {
      if (viewport.scale !== 1) {
        shell.style.removeProperty('--phone-chat-height');
        shell.style.removeProperty('--phone-chat-top');
        return;
      }
      shell.style.setProperty('--phone-chat-height', `${viewport.height}px`);
      shell.style.setProperty('--phone-chat-top', `${viewport.offsetTop}px`);
    };
    update();
    viewport.addEventListener('resize', update);
    viewport.addEventListener('scroll', update);
    return () => {
      viewport.removeEventListener('resize', update);
      viewport.removeEventListener('scroll', update);
      shell.style.removeProperty('--phone-chat-height');
      shell.style.removeProperty('--phone-chat-top');
    };
  }, [phone]);

  // Close the mobile drawer on route change.
  // biome-ignore lint/correctness/useExhaustiveDependencies: close drawer when pathname or phone breakpoint changes
  useEffect(() => {
    setSidebarOpen(false);
  }, [pathname, phone]);

  // Per-route browser tab title.
  useEffect(() => {
    const seg = pathname.split('/').filter(Boolean);
    const first = seg[0];
    let name: string | null;
    if (!first) {
      name = t('nav.dashboard');
    } else if (first === 'agent' && seg[1]) {
      name = `${decodeURIComponent(seg[1])} · ${t('nav.group.chat')}`;
    } else {
      const key = TITLE_KEYS[first];
      name = key ? t(key) : null;
    }
    document.title = name ? `${name} — ReiClaw` : 'ReiClaw';
  }, [pathname]);

  const header = (
    <Header
      phoneChat={phone}
      onMenuToggle={() => setSidebarOpen((open) => !open)}
      onOpenPalette={() => {
        setSidebarOpen(false);
        openPalette();
      }}
      onOpenSettings={() => {
        setSidebarOpen(false);
        setSettingsOpen(true);
      }}
    />
  );

  return (
    <div
      ref={viewportRef}
      className={`${phone ? 'phone-chat-viewport' : 'min-h-screen'} bg-pc-base text-pc-text`}
    >
      {/* Fixed slim icon rail (desktop) + drawer (mobile). */}
      <div
        className={phone ? 'phone-chat-sidebar' : 'contents'}
        data-open={sidebarOpen}
      >
        <Sidebar
          open={sidebarOpen}
          onClose={() => setSidebarOpen(false)}
          mobileFooter={phone ? header : undefined}
        />
      </div>

      {/* Main area — offset by the fixed 56px rail on desktop, full-width on
          mobile. The rail is always slim, so the offset is constant. */}
      <div
        className={`flex flex-col min-w-0 ${phone ? 'h-full' : 'h-screen md:ml-14'}`}
      >
        {!phone && header}
        <ReloadBanner />
        <UnsavedChangesBanner />

        {/* Page content — ErrorBoundary keyed by the first path segment
            so the boundary resets when the user navigates between pages
            (e.g. /agent → /config), but stays mounted across param-only
            changes within a page (e.g. /config/providers → /config/browser).
            Keying on the full pathname remounted the entire route tree
            on every section click and reset scroll/state. */}
        <main
          className={`flex-1 min-h-0 ${phone ? 'relative overflow-hidden' : 'overflow-y-auto'}`}
        >
          {phone && (
            <button
              type="button"
              onClick={() => setSidebarOpen((open) => !open)}
              className="chat-touch-icon phone-chat-navigation"
              aria-label={t('header.open_menu')}
              aria-expanded={sidebarOpen}
            >
              <Menu aria-hidden="true" size={21} />
            </button>
          )}
          <ErrorBoundary key={pathname.split('/')[1] ?? ''}>
            <Outlet context={phone} />
          </ErrorBoundary>
        </main>
      </div>

      {/* Command palette — mounted once for the whole app. Toggled globally
          via ⌘K / Ctrl+K and from the Header search trigger. */}
      <CommandPalette open={paletteOpen} onClose={closePalette} />
      <SettingsModal
        open={settingsOpen}
        onClose={() => setSettingsOpen(false)}
      />
    </div>
  );
}

import { useState, useEffect, useRef } from 'react';
import { Outlet, useLocation, useParams } from 'react-router-dom';
import { Menu } from 'lucide-react';
import Sidebar from '@/components/layout/Sidebar';
import Header from '@/components/layout/Header';
import { ChatDrafts } from '@/lib/chatSessions';
import { navigation } from '@/router/navigation';
import CommandPalette, { useCommandPalette } from '@/components/CommandPalette';
import { ErrorBoundary } from '@/App';
import { SettingsModal } from '@/components/SettingsModal';
import { t } from '@/lib/i18n';

const PHONE_CHAT_MEDIA =
  '(max-width: 767px), (max-width: 1023px) and (max-height: 499px)';

export default function Layout() {
  const { pathname } = useLocation();
  const { open: paletteOpen, openPalette, closePalette } = useCommandPalette();
  const [sidebarOpen, setSidebarOpen] = useState(false);
  const [drafts] = useState(() => new Map<string, string>());
  const { alias } = useParams();
  const section = pathname.split('/')[1];
  const page = navigation.find((item) => item.to === `/${section}`);
  const titleKey = page?.labelKey ?? 'nav.chat';
  const isChat = section === 'agent' && !!alias;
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
  // biome-ignore lint/correctness/useExhaustiveDependencies: close mobile drawer when route or phone breakpoint changes
  useEffect(() => {
    setSidebarOpen(false);
  }, [pathname, phone]);

  const title = isChat ? `${alias} · ${t(titleKey)}` : t(titleKey);
  useEffect(() => {
    document.title = `${title} — ReiClaw`;
  }, [title]);

  const openSettings = () => {
    setSidebarOpen(false);
    setSettingsOpen(true);
  };

  const header = (
    <Header
      titleKey={titleKey}
      phoneChat={phone}
      onMenuToggle={() => setSidebarOpen((open) => !open)}
      onOpenPalette={() => {
        setSidebarOpen(false);
        openPalette();
      }}
      onOpenSettings={openSettings}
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
          <ErrorBoundary key={section}>
            <ChatDrafts.Provider value={drafts}>
              <Outlet context={phone} />
            </ChatDrafts.Provider>
          </ErrorBoundary>
        </main>
      </div>

      {/* Command palette — mounted once for the whole app. Toggled globally
          via ⌘K / Ctrl+K and from the Header search trigger. */}
      <CommandPalette
        open={paletteOpen}
        onClose={closePalette}
        onOpenSettings={openSettings}
      />
      <SettingsModal
        open={settingsOpen}
        onClose={() => setSettingsOpen(false)}
      />
    </div>
  );
}

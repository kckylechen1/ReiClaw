import { NavLink } from 'react-router-dom';
import { basePath } from '../../lib/basePath';
import { navigation } from '@/router/navigation';
import { t } from '@/lib/i18n';
import { type ReactNode, useEffect, useState } from 'react';
import { getStatus } from '@/lib/api';
import type { StatusResponse } from '@/types/api';

type NavItem = (typeof navigation)[number];

// ── Desktop rail item ───────────────────────────────────────────────────────
// Icon-only nav item for the slim rail. The icon is the affordance; the label
// is exposed three ways: title (native tooltip), aria-label (screen readers),
// and a token-styled popover to the right shown on hover OR keyboard focus.
// Active state = accent icon + a 2px left accent bar + subtle accent tint, with
// aria-current="page" so assistive tech announces the current section.
function RailNavItem({
  item,
  onClick,
}: {
  item: NavItem;
  onClick: () => void;
}) {
  const { to, icon: Icon, labelKey } = item;
  const text = t(labelKey);
  return (
    <NavLink
      to={to}
      onClick={onClick}
      title={text}
      aria-label={text}
      className={({ isActive }) =>
        [
          'group relative flex h-10 w-10 mx-auto items-center justify-center',
          'rounded-[var(--radius-md)] transition-colors duration-150',
          'focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)]',
          isActive
            ? 'bg-pc-accent/10 text-pc-accent'
            : 'text-pc-text-muted hover:text-pc-text-secondary hover:bg-[var(--pc-hover)]',
        ].join(' ')
      }
    >
      {({ isActive }) => (
        <>
          {/* 2px left accent bar marking the active item against the rail edge. */}
          {isActive && (
            <span
              aria-hidden="true"
              className="absolute left-0 top-1.5 bottom-1.5 w-0.5 rounded-full bg-pc-accent"
            />
          )}
          <Icon
            className={`h-[22px] w-[22px] shrink-0 transition-colors ${
              isActive ? 'text-pc-accent' : 'group-hover:text-pc-text-secondary'
            }`}
          />
          {/* Tooltip popover to the right — appears on pointer hover and on
              keyboard focus (focus-within) so the rail is usable without a
              mouse. Token-styled; non-interactive so it never traps focus. */}
          <span
            role="tooltip"
            className="pointer-events-none absolute left-full ml-2 z-9999 whitespace-nowrap rounded-[var(--radius-sm)] px-2 py-1 text-xs opacity-0 transition-opacity group-hover:opacity-100 group-focus-visible:opacity-100"
            style={{
              background: 'var(--pc-bg-elevated)',
              color: 'var(--pc-text-primary)',
              border: '1px solid var(--pc-border)',
            }}
          >
            {text}
          </span>
        </>
      )}
    </NavLink>
  );
}

// ── Mobile drawer item ──────────────────────────────────────────────────────
// Full labelled row (icon + text) for the mobile drawer, with the same calm
// active treatment as before: subtle accent tint, 2px left accent bar, accent
// icon, and aria-current via NavLink.
function DrawerNavItem({
  item,
  onClick,
}: {
  item: NavItem;
  onClick: () => void;
}) {
  const { to, icon: Icon, labelKey } = item;
  const text = t(labelKey);
  return (
    <NavLink
      to={to}
      onClick={onClick}
      className={({ isActive }) =>
        [
          'group relative flex items-center justify-start gap-3 px-3 py-2',
          'rounded-[var(--radius-md)] text-sm font-medium transition-colors duration-150',
          isActive
            ? 'bg-pc-accent/10 text-pc-text'
            : 'text-pc-text-muted hover:text-pc-text-secondary hover:bg-[var(--pc-hover)]',
        ].join(' ')
      }
    >
      {({ isActive }) => (
        <>
          {isActive && (
            <span
              aria-hidden="true"
              className="absolute left-0 top-1.5 bottom-1.5 w-0.5 rounded-full bg-pc-accent"
            />
          )}
          <Icon
            className={`h-[22px] w-[22px] shrink-0 transition-colors ${
              isActive ? 'text-pc-accent' : 'group-hover:text-pc-text-secondary'
            }`}
          />
          <span className="whitespace-nowrap">{text}</span>
        </>
      )}
    </NavLink>
  );
}

interface SidebarProps {
  open: boolean;
  onClose: () => void;
  mobileFooter?: ReactNode;
}

export default function Sidebar({ open, onClose, mobileFooter }: SidebarProps) {
  const [status, setStatus] = useState<StatusResponse | null>(null);
  useEffect(() => {
    getStatus()
      .then(setStatus)
      .catch(() => {
        /* silently ignore */
      });
  }, []);
  const version = status?.version ?? null;

  return (
    <>
      {/* Backdrop — mobile only */}
      {open && (
        <div
          className="md:hidden fixed inset-0 z-40 bg-black/60 backdrop-blur-sm transition-opacity"
          onClick={onClose}
          onKeyDown={(e) => {
            if (e.key === 'Escape') onClose();
          }}
          role="button"
          tabIndex={-1}
          aria-label={t('sidebar.close_menu')}
        />
      )}

      <aside
        className="hidden md:flex fixed top-0 left-0 h-screen w-14 flex-col border-r z-50"
        style={{
          background: 'var(--pc-bg-sidebar)',
          borderColor: 'var(--pc-border)',
        }}
        aria-label={t('nav.aria.primary')}
      >
        <RailLogo />
        <nav
          className="flex-1 overflow-y-auto py-3 px-1.5"
          aria-label={t('nav.aria.primary')}
        >
          {navigation.map((item) => (
            <RailNavItem key={item.to} item={item} onClick={onClose} />
          ))}
        </nav>
        <RailFooter version={version} />
      </aside>

      {/* Mobile drawer — labelled full version (icons + labels), slides in/out. */}
      <aside
        className={[
          'md:hidden fixed top-0 left-0 h-screen w-60 flex flex-col border-r z-50 transition-transform duration-200 ease-out',
          open ? 'translate-x-0' : '-translate-x-full',
        ].join(' ')}
        style={{
          background: 'var(--pc-bg-sidebar)',
          borderColor: 'var(--pc-border)',
        }}
        aria-label={t('sidebar.mobile_menu')}
      >
        <DrawerLogo />
        <nav
          className="flex-1 overflow-y-auto py-3 px-2 space-y-0.5"
          aria-label={t('nav.aria.primary')}
        >
          {navigation.map((item) => (
            <DrawerNavItem key={item.to} item={item} onClick={onClose} />
          ))}
        </nav>
        {mobileFooter}
        <DrawerFooter version={version} />
      </aside>
    </>
  );
}

// ── Logo / mark ─────────────────────────────────────────────────────────────

// Compact mark for the slim rail — the logo image only, centered, no wordmark.
function RailLogo() {
  return (
    <div
      className="flex items-center justify-center border-b shrink-0"
      style={{ borderColor: 'var(--pc-border)', height: '56px' }}
    >
      <div className="relative shrink-0">
        <div
          className="absolute -inset-1.5 rounded-xl"
          style={{
            background:
              'linear-gradient(135deg, rgba(var(--pc-accent-rgb), 0.15), rgba(var(--pc-accent-rgb), 0.05))',
          }}
        />
        <img
          src={`${basePath}/_app/rei-192.png`}
          alt={t('sidebar.logo_alt')}
          className="relative h-8 w-8 rounded-xl object-cover"
          onError={(e) => {
            e.currentTarget.style.display = 'none';
          }}
        />
      </div>
    </div>
  );
}

// Full mark + wordmark for the mobile drawer.
function DrawerLogo() {
  return (
    <div
      className="flex items-center border-b shrink-0 overflow-hidden"
      style={{
        borderColor: 'var(--pc-border)',
        height: '56px',
        padding: '0 16px',
        gap: '12px',
      }}
    >
      <div className="relative shrink-0">
        <div
          className="absolute -inset-1.5 rounded-xl"
          style={{
            background:
              'linear-gradient(135deg, rgba(var(--pc-accent-rgb), 0.15), rgba(var(--pc-accent-rgb), 0.05))',
          }}
        />
        <img
          src={`${basePath}/_app/rei-192.png`}
          alt={t('sidebar.logo_alt')}
          className="relative h-9 w-9 rounded-xl object-cover"
          onError={(e) => {
            e.currentTarget.style.display = 'none';
          }}
        />
      </div>
      <span
        className="text-sm font-semibold tracking-wide whitespace-nowrap"
        style={{ color: 'var(--pc-text-primary)' }}
      >
        {t('sidebar.brand')}
      </span>
    </div>
  );
}

// ── Footers ─────────────────────────────────────────────────────────────────

interface FooterProps {
  version: string | null;
}

// Rail footer — the version tag, centered, with a native tooltip carrying the
// full "ZeroClaw Gateway vX" string since the rail has no room for the label.
function RailFooter({ version }: FooterProps) {
  const title = version
    ? `${t('sidebar.gateway')} v${version}`
    : t('sidebar.gateway');
  return (
    <div
      className="border-t shrink-0 flex items-center justify-center"
      style={{ borderColor: 'var(--pc-border)', padding: '10px 0' }}
    >
      {version && (
        <span
          title={title}
          style={{ fontSize: '9px', color: 'var(--pc-text-faint)' }}
        >
          v{version}
        </span>
      )}
    </div>
  );
}

// Drawer footer — full labelled gateway line for mobile.
function DrawerFooter({ version }: FooterProps) {
  return (
    <div
      className="px-5 py-4 border-t text-[10px] uppercase tracking-wider"
      style={{ borderColor: 'var(--pc-border)', color: 'var(--pc-text-faint)' }}
    >
      <span>{t('sidebar.gateway')}</span>
      {version && (
        <div
          className="mt-0.5 normal-case tracking-normal"
          style={{ fontSize: '9px' }}
        >
          v{version}
        </div>
      )}
    </div>
  );
}

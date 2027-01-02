import {
  useEffect,
  useRef,
  type CSSProperties,
  type KeyboardEventHandler,
  type MouseEvent,
  type ReactNode,
  type RefObject,
} from 'react';

const FOCUSABLE_SELECTOR =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

// Module-level refcount so nested dialogs (e.g. ConfirmDialog or OwnerKeyDialog
// opened above another modal) never unlock body scrolling prematurely.
let openDialogCount = 0;
let savedBodyOverflow: string | null = null;

function lockBodyScroll(): () => void {
  if (typeof document === 'undefined' || !document.body) return () => {};
  if (openDialogCount === 0) {
    savedBodyOverflow = document.body.style.overflow;
    document.body.style.overflow = 'hidden';
  }
  openDialogCount += 1;
  return () => {
    openDialogCount = Math.max(0, openDialogCount - 1);
    if (openDialogCount === 0 && document.body) {
      document.body.style.overflow = savedBodyOverflow ?? '';
      savedBodyOverflow = null;
    }
  };
}

/**
 * Enforces WCAG 2.2 SC 4.1.2 (ARIA14 / ARIA16): every modal or drawer dialog
 * must declare an accessible name via `aria-labelledby` or `aria-label`.
 */
export type DialogAccessibleName =
  | { 'aria-labelledby': string; 'aria-label'?: string }
  | { 'aria-label': string; 'aria-labelledby'?: string };

export interface UseNativeDialogOptions {
  open: boolean;
  onClose: () => void;
  ariaLabelledBy?: string;
  initialFocusRef?: RefObject<HTMLElement | null>;
  closeOnBackdropClick?: boolean;
  closeOnEscape?: boolean;
}

/**
 * Shared lifecycle hook for native `<dialog>` primitives (`ModalDialog` and
 * `DrawerDialog`). Manages `showModal()` / `close()`, body scroll locking,
 * initial focus placement, focus restoration to the opener on close, Escape
 * dismissal via the native `cancel` event, and safe backdrop click dismissal.
 */
export function useNativeDialog({
  open,
  onClose,
  ariaLabelledBy,
  initialFocusRef,
  closeOnBackdropClick = true,
  closeOnEscape = true,
}: UseNativeDialogOptions) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const closeOnEscapeRef = useRef(closeOnEscape);
  closeOnEscapeRef.current = closeOnEscape;
  const mouseDownInsidePanelRef = useRef(false);

  useEffect(() => {
    if (!open) return;
    const el = dialogRef.current;
    if (!el) return;

    const previouslyFocused = document.activeElement as HTMLElement | null;
    const unlockScroll = lockBodyScroll();

    if (!el.open && typeof el.showModal === 'function') {
      el.showModal();
    }

    // Move initial focus to the caller's preferred control, an [autofocus]
    // descendant, the first focusable control, or the dialog heading (G59).
    if (initialFocusRef?.current) {
      initialFocusRef.current.focus();
    } else {
      const autoFocusEl = el.querySelector<HTMLElement>('[autofocus]');
      if (autoFocusEl) {
        autoFocusEl.focus();
      } else {
        const firstFocusable = el.querySelector<HTMLElement>(FOCUSABLE_SELECTOR);
        if (firstFocusable) {
          firstFocusable.focus();
        } else if (ariaLabelledBy) {
          const heading = document.getElementById(ariaLabelledBy);
          if (heading) {
            if (!heading.hasAttribute('tabindex')) {
              heading.setAttribute('tabindex', '-1');
            }
            heading.focus();
          }
        } else {
          el.focus();
        }
      }
    }

    return () => {
      unlockScroll();
      if (el.open && typeof el.close === 'function') {
        el.close();
      }
      if (
        previouslyFocused &&
        previouslyFocused.isConnected &&
        typeof previouslyFocused.focus === 'function'
      ) {
        previouslyFocused.focus();
      }
    };
  }, [open, ariaLabelledBy, initialFocusRef]);

  const handleCancel = (e: React.SyntheticEvent<HTMLDialogElement, Event>) => {
    // Always prevent the browser from closing the `<dialog>` behind React's
    // back; React owns `open` and calls `close()` in the cleanup effect.
    e.preventDefault();
    if (closeOnEscapeRef.current) {
      onCloseRef.current();
    }
  };

  const handleMouseDown = (e: MouseEvent<HTMLDialogElement>) => {
    mouseDownInsidePanelRef.current = e.target !== e.currentTarget;
  };

  const handleClick = (e: MouseEvent<HTMLDialogElement>) => {
    const startedInside = mouseDownInsidePanelRef.current;
    mouseDownInsidePanelRef.current = false;
    if (!closeOnBackdropClick || startedInside) return;
    if (e.target === e.currentTarget) {
      onCloseRef.current();
    }
  };

  return {
    dialogRef,
    handleCancel,
    handleMouseDown,
    handleClick,
  };
}

export type ModalDialogProps = DialogAccessibleName & {
  /** Whether the modal is open and mounted. */
  open: boolean;
  /** Called on Escape (`cancel` event) or backdrop click. */
  onClose: () => void;
  /** Optional description element ID for `aria-describedby`. */
  'aria-describedby'?: string;
  /** Optional preferred element to receive focus when the modal opens. */
  initialFocusRef?: RefObject<HTMLElement | null>;
  /** Whether clicking the backdrop closes the modal. Defaults to `true`. */
  closeOnBackdropClick?: boolean;
  /** Whether pressing Escape closes the modal. Defaults to `true`. */
  closeOnEscape?: boolean;
  /** Vertical placement in the viewport. Defaults to `'center'`. */
  align?: 'center' | 'top';
  /** Extra classes applied to the native `<dialog>` element (e.g. max-width, backdrop). */
  className?: string;
  /** Extra classes applied to the inner modal surface container. */
  panelClassName?: string;
  /** Optional inline style applied to the inner modal surface container. */
  panelStyle?: CSSProperties;
  /** Optional ref forwarded to the inner modal surface container. */
  panelRef?: RefObject<HTMLDivElement | null>;
  /** Optional keydown handler on the `<dialog>` element. */
  onKeyDown?: KeyboardEventHandler<HTMLDialogElement>;
  children: ReactNode;
};

/**
 * Shared accessible modal dialog primitive backed by native `<dialog>` and
 * `showModal()`. Relying on native top-layer semantics provides automatic
 * background inertness, dialog role/modal state (G108), Escape dismissal via
 * `cancel` (G202/G21), initial focus placement, and focus restoration (G59).
 */
export function ModalDialog({
  open,
  onClose,
  'aria-labelledby': ariaLabelledBy,
  'aria-label': ariaLabel,
  'aria-describedby': ariaDescribedBy,
  initialFocusRef,
  closeOnBackdropClick = true,
  closeOnEscape = true,
  align = 'center',
  className = '',
  panelClassName = '',
  panelStyle,
  panelRef,
  onKeyDown,
  children,
}: ModalDialogProps) {
  const { dialogRef, handleCancel, handleMouseDown, handleClick } = useNativeDialog({
    open,
    onClose,
    ariaLabelledBy,
    initialFocusRef,
    closeOnBackdropClick,
    closeOnEscape,
  });

  if (!open) return null;

  return (
    <dialog
      ref={dialogRef}
      aria-labelledby={ariaLabelledBy}
      aria-label={ariaLabel}
      aria-describedby={ariaDescribedBy}
      onCancel={handleCancel}
      onMouseDown={handleMouseDown}
      onClick={handleClick}
      onKeyDown={onKeyDown}
      className={[
        'pc-dialog',
        align === 'top' ? 'pc-dialog--top' : '',
        className,
      ]
        .filter(Boolean)
        .join(' ')}
    >
      <div ref={panelRef} className={panelClassName} style={panelStyle}>
        {children}
      </div>
    </dialog>
  );
}

export default ModalDialog;

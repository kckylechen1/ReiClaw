import type { CSSProperties, KeyboardEventHandler, ReactNode, RefObject } from 'react';
import {
  useNativeDialog,
  type DialogAccessibleName,
} from './ModalDialog';

export type DrawerDialogProps = DialogAccessibleName & {
  /** Whether the drawer is open and mounted. */
  open: boolean;
  /** Called on Escape (`cancel` event) or backdrop click. */
  onClose: () => void;
  /** Edge the drawer slides in from. Defaults to `'right'`. */
  side?: 'left' | 'right';
  /** Optional description element ID for `aria-describedby`. */
  'aria-describedby'?: string;
  /** Optional preferred element to receive focus when the drawer opens. */
  initialFocusRef?: RefObject<HTMLElement | null>;
  /** Whether clicking the backdrop closes the drawer. Defaults to `true`. */
  closeOnBackdropClick?: boolean;
  /** Whether pressing Escape closes the drawer. Defaults to `true`. */
  closeOnEscape?: boolean;
  /** Extra classes applied to the native `<dialog>` element (e.g. width, backdrop). */
  className?: string;
  /** Extra classes applied to the inner drawer surface container. */
  panelClassName?: string;
  /** Optional inline style applied to the inner drawer surface container. */
  panelStyle?: CSSProperties;
  /** Optional ref forwarded to the inner drawer surface container. */
  panelRef?: RefObject<HTMLDivElement | null>;
  /** Optional keydown handler on the `<dialog>` element. */
  onKeyDown?: KeyboardEventHandler<HTMLDialogElement>;
  children: ReactNode;
};

/**
 * Shared accessible slide-over drawer primitive backed by native `<dialog>`
 * and `showModal()`. Anchors full-height to the left or right viewport edge
 * while providing browser-native top-layer inertness, Escape dismissal, and
 * focus restoration.
 */
export function DrawerDialog({
  open,
  onClose,
  side = 'right',
  'aria-labelledby': ariaLabelledBy,
  'aria-label': ariaLabel,
  'aria-describedby': ariaDescribedBy,
  initialFocusRef,
  closeOnBackdropClick = true,
  closeOnEscape = true,
  className = '',
  panelClassName = '',
  panelStyle,
  panelRef,
  onKeyDown,
  children,
}: DrawerDialogProps) {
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
        'pc-drawer',
        side === 'left' ? 'pc-drawer--left' : 'pc-drawer--right',
        className,
      ]
        .filter(Boolean)
        .join(' ')}
    >
      <div
        ref={panelRef}
        className={[
          'h-full w-full',
          side === 'left' ? 'animate-slide-in-left' : 'animate-slide-in-right',
          panelClassName,
        ]
          .filter(Boolean)
          .join(' ')}
        style={panelStyle}
      >
        {children}
      </div>
    </dialog>
  );
}

export default DrawerDialog;

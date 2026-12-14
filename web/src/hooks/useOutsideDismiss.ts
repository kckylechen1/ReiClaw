import { useEffect, type RefObject } from 'react';

/** While `active`, call `onDismiss` when a press lands outside `ref`. */
export function useOutsideDismiss(
  ref: RefObject<Element | null>,
  active: boolean,
  onDismiss: () => void,
  event: 'mousedown' | 'pointerdown' = 'mousedown',
) {
  useEffect(() => {
    if (!active) return;
    const handle = (e: Event) => {
      if (ref.current && !ref.current.contains(e.target as Node)) onDismiss();
    };
    document.addEventListener(event, handle);
    return () => document.removeEventListener(event, handle);
  }, [ref, active, onDismiss, event]);
}

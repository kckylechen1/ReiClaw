import { createContext, useContext, useCallback, useRef } from 'react';

/**
 * In-memory draft store that survives component unmounts but not page reloads.
 * Keyed by an arbitrary string (e.g. route path or conversation id).
 */

export interface DraftAttachment {
  id: string;
  name: string;
}

interface DraftEntry {
  text: string;
  attachments: DraftAttachment[];
}

export interface DraftContextType {
  getDraft: (key: string) => string;
  setDraft: (key: string, value: string) => void;
  getDraftAttachments: (key: string) => DraftAttachment[];
  setDraftAttachments: (key: string, attachments: DraftAttachment[]) => void;
  clearDraft: (key: string) => void;
}

const EMPTY_ATTACHMENTS: DraftAttachment[] = [];

export const DraftContext = createContext<DraftContextType>({
  getDraft: () => '',
  setDraft: () => {},
  getDraftAttachments: () => EMPTY_ATTACHMENTS,
  setDraftAttachments: () => {},
  clearDraft: () => {},
});

export function useDraftStore(): DraftContextType {
  const store = useRef<Map<string, DraftEntry>>(new Map());

  const getDraft = useCallback((key: string): string => {
    return store.current.get(key)?.text ?? '';
  }, []);

  const setDraft = useCallback((key: string, value: string): void => {
    const prev = store.current.get(key);
    const attachments = prev?.attachments ?? [];
    if (!value && attachments.length === 0) {
      store.current.delete(key);
    } else {
      store.current.set(key, { text: value, attachments });
    }
  }, []);

  const getDraftAttachments = useCallback((key: string): DraftAttachment[] => {
    return store.current.get(key)?.attachments ?? EMPTY_ATTACHMENTS;
  }, []);

  const setDraftAttachments = useCallback((key: string, attachments: DraftAttachment[]): void => {
    const prev = store.current.get(key);
    const text = prev?.text ?? '';
    if (!text && attachments.length === 0) {
      store.current.delete(key);
    } else {
      store.current.set(key, { text, attachments });
    }
  }, []);

  const clearDraft = useCallback((key: string): void => {
    store.current.delete(key);
  }, []);

  return { getDraft, setDraft, getDraftAttachments, setDraftAttachments, clearDraft };
}

export function useDraft(key: string) {
  const { getDraft, setDraft, getDraftAttachments, setDraftAttachments, clearDraft } = useContext(DraftContext);
  const saveDraft = useCallback((value: string) => setDraft(key, value), [setDraft, key]);
  const saveDraftAttachments = useCallback(
    (attachments: DraftAttachment[]) => setDraftAttachments(key, attachments),
    [setDraftAttachments, key],
  );
  const clear = useCallback(() => clearDraft(key), [clearDraft, key]);
  return {
    draft: getDraft(key),
    saveDraft,
    draftAttachments: getDraftAttachments(key),
    saveDraftAttachments,
    clearDraft: clear,
  };
}

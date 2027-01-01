// The settings form. It shows the fixed fields of one managed entity (see
// managedSections.ts), in that order, and saves every changed one as a single
// PATCH. Inputs follow the server's `kind`; reference fields list the live
// aliases. A refused save binds to the field named by the error's path.

import { useEffect, useMemo, useState } from 'react';
import { Link } from 'react-router-dom';
import {
  ExternalLink,
  Eye,
  EyeOff,
  List as ListIcon,
  Plus,
  Save,
  Trash2,
  Type as TypeIcon,
  X,
} from 'lucide-react';
import ToolPermissionGrid, {
  type ToolPermissionGridValue,
} from '@/components/ToolPermissionGrid';
import { profileLevelFromDraft } from '@/components/ToolPermissionGrid.logic';
import { Badge, Button, ComboBox, Select } from '@/components/ui';
import { entityConfigPath, type EntityKind } from '@/lib/entityLinks';
import { t } from '@/lib/i18n';
import { managedFields, type ManagedField } from '@/lib/managedSections';
import {
  ApiError,
  descriptionForPath,
  fetchConfigSchema,
  getCatalogModels,
  listProps,
  patchConfig,
  resolveAliasSource,
  type ConfigApiError,
  type DriftEntry,
  type ListResponseEntry,
  type PatchOp,
} from '../../lib/api';
import { useConfigDraft } from '../../lib/draftStore';
import {
  isLocalModelProviderName,
  primeModelProviderCatalog,
} from '../../lib/modelProviders';
import EntityEnabledToggle from '../EntityEnabledToggle';

type Field = ManagedField & { entry: ListResponseEntry };

/**
 * Inline switch for a `bool` field. Track + thumb pattern with an
 * adjacent `true` / `false` label so the form stays readable when
 * dense. The component is dumb — it takes the current `value` and
 * fires `onChange(next)` on click; the parent owns the draft state.
 */
function BoolSwitch({
  id,
  value,
  onChange,
}: {
  id?: string;
  value: boolean;
  onChange: (next: boolean) => void;
}) {
  return (
    <button
      type="button"
      id={id}
      role="switch"
      aria-checked={value}
      onClick={() => onChange(!value)}
      className="inline-flex items-center gap-2 rounded-full px-1 py-1 select-none"
      style={{
        background: value
          ? 'var(--color-status-success-alpha-08)'
          : 'var(--pc-bg-elevated)',
        border: '1px solid',
        borderColor: value
          ? 'var(--color-status-success-alpha-20)'
          : 'var(--pc-border)',
      }}
    >
      <span
        className="relative inline-block h-4 w-7 rounded-full transition-colors"
        style={{
          background: value
            ? 'var(--color-status-success)'
            : 'var(--pc-border)',
        }}
      >
        <span
          className="absolute top-0.5 h-3 w-3 rounded-full bg-white transition-all"
          style={{ left: value ? 'calc(100% - 14px)' : '2px' }}
        />
      </span>
      <span
        className="text-xs font-medium pr-2"
        style={{
          color: value ? 'var(--color-status-success)' : 'var(--pc-text-muted)',
        }}
      >
        {value ? 'true' : 'false'}
      </span>
    </button>
  );
}

interface FieldFormProps {
  /** Dotted prefix of the entity, e.g. `agents.main`. */
  prefix: string;
  /** Called after a successful save. */
  onSaved?: () => void;
  /** Hide the reset button on each row. */
  showDelete?: boolean;
  title?: string;
  /** Differences between the running settings and config.toml. */
  showDrift?: boolean;
  /** Render the save bar in place instead of pinned to the bottom. */
  inlineSaveBar?: boolean;
}

// Common acronyms that should render fully upper-cased in a humanized label
// (so `api_key` → "API Key", `mcp` → "MCP", not "Api Key" / "Mcp").
const LABEL_ACRONYMS = new Set([
  'api',
  'url',
  'uri',
  'id',
  'ip',
  'ui',
  'os',
  'db',
  'vm',
  'ai',
  'llm',
  'mcp',
  'tts',
  'acp',
  'ttl',
  'sop',
  'cpu',
  'ram',
  'gpu',
  'dns',
  'ssl',
  'tls',
  'json',
  'toml',
  'yaml',
  'csv',
  'sql',
  'jwt',
  'sse',
  'ws',
  'wss',
  'http',
  'https',
  'rpc',
  'grpc',
  'cli',
  'sdk',
  'pdf',
  'cwd',
  'env',
]);

function fieldLabel(name: string): string {
  return name
    .split(/[._]/)
    .map((w) =>
      LABEL_ACRONYMS.has(w)
        ? w.toUpperCase()
        : w.charAt(0).toUpperCase() + w.slice(1),
    )
    .join(' ');
}

function requirement({
  path,
  name,
}: Field): { label: string; required: boolean } | null {
  if (path.startsWith('providers.models.')) {
    if (name === 'model')
      return { label: t('fieldform.badge_required'), required: true };
    if (name === 'uri')
      return { label: t('fieldform.badge_endpoint_option'), required: false };
    if (name === 'api_key') {
      return isLocalModelProviderPath(path)
        ? {
            label: t('fieldform.badge_optional_for_remote_auth'),
            required: false,
          }
        : {
            label: t('fieldform.badge_required_for_api_key_auth'),
            required: true,
          };
    }
  }
  if (path.startsWith('agents.')) {
    return ['model_provider', 'risk_profile', 'runtime_profile'].includes(name)
      ? { label: t('fieldform.badge_required'), required: true }
      : { label: t('fieldform.badge_optional'), required: false };
  }
  return null;
}

function isLocalModelProviderPath(path: string): boolean {
  const provider = path.match(/^providers\.models\.([^.]+)\./)?.[1] ?? '';
  return isLocalModelProviderName(provider);
}

function modelFallbackExample(path: string): string {
  return isLocalModelProviderPath(path)
    ? 'llama3.2'
    : 'claude-sonnet-4-5-20251101';
}

function defaultInputValue(entry: ListResponseEntry): string {
  const v = entry.value;
  const unset = v === undefined || v === null || v === '<unset>';
  if (entry.kind === 'string-array') {
    if (unset) return '[]';
    return typeof v === 'string' ? v : JSON.stringify(v);
  }
  return unset ? '' : String(v);
}

function parseInput(entry: ListResponseEntry, raw: string): unknown {
  if (entry.is_secret) return raw;
  switch (entry.kind) {
    case 'bool':
      return raw === 'true';
    case 'string-array': {
      const rows = parseArrayDraft(raw);
      // `Option<Vec<_>>` keeps "not set" apart from an empty list.
      return rows.length === 0 && isOptionalArray(entry.type_hint)
        ? null
        : rows;
    }
    case 'integer':
    case 'float': {
      const n = Number(raw);
      return raw.trim() === '' || Number.isNaN(n) ? raw : n;
    }
    default:
      return raw;
  }
}

function isChanged(entry: ListResponseEntry, raw: string): boolean {
  // An empty secret box means "keep the stored value".
  if (entry.is_secret && raw.length === 0) return false;
  return raw !== defaultInputValue(entry);
}

// Parse the draft string for a Vec<String> field. Accepts the JSON-array
// form (the canonical shape both the chip editor and the textarea view
// emit), with comma- / newline-separated as a fallback for hand-typed
// freeform input. Trims whitespace and drops empty entries on save.
function parseArrayDraft(raw: string): string[] {
  const trimmed = raw.trim();
  if (!trimmed) return [];
  if (trimmed.startsWith('[')) {
    try {
      const parsed = JSON.parse(trimmed);
      if (Array.isArray(parsed)) {
        return parsed
          .map((v) => String(v))
          .map((s) => s.trim())
          .filter((s) => s.length > 0);
      }
    } catch {
      /* fall through to freeform split */
    }
  }
  return raw
    .split(/[\n,]/)
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
}

function parseArrayRows(value: string): string[] {
  if (!value) return [];
  try {
    const parsed = JSON.parse(value);
    if (Array.isArray(parsed)) return parsed.map((v) => String(v));
  } catch {
    // Fallback: comma- or newline-separated freeform.
    return value
      .split(/[\n,]/)
      .map((s) => s.trim())
      .filter((s) => s.length > 0);
  }
  return [];
}

// `Option<Vec<String>>` carries a three-state distinction: None / [] / ["a"].
// Detected via type_hint so the chip editor can offer a separate "Clear (set
// to none)" affordance and the save path can emit `null` for empty + optional.
function isOptionalArray(typeHint: string): boolean {
  const compact = typeHint.replace(/\s+/g, '');
  return (
    compact.startsWith('Option<Vec<') || compact.startsWith('Option<HashSet<')
  );
}

// A hint only; the server decides at save time.
function validationHint(field: Field, raw: string): string | null {
  const { entry } = field;
  if (entry.is_secret) return null;
  const trimmed = raw.trim();
  if (
    (entry.kind === 'integer' || entry.kind === 'float') &&
    trimmed.length > 0
  ) {
    const n = Number(trimmed);
    if (!Number.isFinite(n)) {
      return t(
        entry.kind === 'integer'
          ? 'cfg.field.validation.mustBeWholeNumber'
          : 'cfg.field.validation.mustBeNumber',
      );
    }
    if (entry.kind === 'integer' && !Number.isInteger(n)) {
      return t('cfg.field.validation.noDecimals');
    }
  }
  if (
    trimmed.length > 0 ||
    entry.kind === 'bool' ||
    entry.kind === 'string-array'
  )
    return null;
  const badge = requirement(field);
  const mayBeEmpty = badge
    ? !badge.required
    : field.source !== null || entry.type_hint.startsWith('Option<');
  return mayBeEmpty ? null : t('cfg.field.validation.required');
}

// Model lists per provider alias, kept until the next navigation.
let modelsCache: Record<string, { models: string[]; failed: boolean }> = {};

/** Forget the model lists, so an alias added elsewhere shows up. */
export function clearFieldFormCatalogCaches() {
  modelsCache = {};
}

/** The provider's known models. `null` while loading or when not asked for. */
function useProviderModels(path: string, enabled: boolean) {
  const [state, setState] = useState<{
    models: string[];
    failed: boolean;
  } | null>(null);
  useEffect(() => {
    if (!enabled) return;
    void primeModelProviderCatalog();
    const key = path.split('.').slice(2, 4).join('.');
    const cached = modelsCache[key];
    if (cached) {
      setState(cached);
      return;
    }
    let cancelled = false;
    void getCatalogModels(key)
      .then((r) => ({
        models: r.models,
        failed: !r.live && r.models.length === 0,
      }))
      .catch(() => ({ models: [], failed: true }))
      .then((next) => {
        modelsCache[key] = next;
        if (!cancelled) setState(next);
      });
    return () => {
      cancelled = true;
    };
  }, [path, enabled]);
  return state;
}

/** The live aliases a reference field can name. `null` while loading. */
function useAliases(source: string | null) {
  const [values, setValues] = useState<string[] | null>(null);
  useEffect(() => {
    if (!source) return;
    let cancelled = false;
    void resolveAliasSource(source)
      .then((r) => r.values)
      .catch(() => [])
      .then((next) => {
        if (!cancelled) setValues(next);
      });
    return () => {
      cancelled = true;
    };
  }, [source]);
  return values;
}

const SOURCE_ENTITY: Record<string, EntityKind> = {
  model_providers: 'model-provider',
  risk_profiles: 'risk-profile',
};

// Secret field renderer. A populated secret shows a static "set" indicator and
// a Change button so the stored value (and its length) is never represented in
// the DOM until the operator opts in. Entering change mode reveals a masked
// input with a reveal/hide eye toggle and a cancel control that reverts to the
// set state. An unset secret renders the input directly with no cancel.
//
// The draft contract is unchanged: an empty value means "keep the stored
// secret" (handled by handleSave's `e.is_secret && raw.length === 0` guard), so
// cancelling clears the draft back to empty.
function SecretField({
  inputId,
  populated,
  value,
  onChange,
}: {
  inputId: string;
  populated: boolean;
  value: string;
  onChange: (next: string) => void;
}) {
  // Start in change mode when a populated field already carries a staged draft
  // value (operator typed a replacement, navigated away, came back). Otherwise
  // the pending edit would hide behind the "set" indicator and the operator
  // could not see or read back their own unsaved change.
  const [changing, setChanging] = useState(populated && value.length > 0);
  const [revealed, setRevealed] = useState(false);

  const editing = !populated || changing;

  if (!editing) {
    return (
      <button
        type="button"
        onClick={() => {
          setChanging(true);
          setRevealed(false);
        }}
        className="btn-secondary text-sm px-3 py-1.5 inline-flex items-center gap-1"
      >
        {t('fieldform.secret_change')}
      </button>
    );
  }

  return (
    <div className="flex items-center gap-2">
      <div className="relative flex-1">
        <input
          id={inputId}
          type={revealed ? 'text' : 'password'}
          value={value}
          onChange={(e) => onChange(e.target.value)}
          className="input-electric w-full px-3 py-2 pr-10 text-sm"
          placeholder={t('fieldform.secret_enter_placeholder')}
          autoComplete="off"
        />
        <button
          type="button"
          onClick={() => setRevealed((r) => !r)}
          title={
            revealed ? t('fieldform.secret_hide') : t('fieldform.secret_reveal')
          }
          aria-label={
            revealed ? t('fieldform.secret_hide') : t('fieldform.secret_reveal')
          }
          aria-pressed={revealed}
          className="btn-icon absolute right-1.5 top-1/2 -translate-y-1/2"
        >
          {revealed ? (
            <EyeOff className="h-4 w-4" />
          ) : (
            <Eye className="h-4 w-4" />
          )}
        </button>
      </div>
      {populated && (
        <button
          type="button"
          onClick={() => {
            onChange('');
            setChanging(false);
            setRevealed(false);
          }}
          title={t('fieldform.secret_cancel_change')}
          aria-label={t('fieldform.secret_cancel_change')}
          className="btn-icon flex-shrink-0"
        >
          <X className="h-4 w-4" />
        </button>
      )}
    </div>
  );
}

const PERMISSION_LISTS = [
  'allowed_tools',
  'excluded_tools',
  'auto_approve',
  'always_ask',
] as const;

export default function FieldForm({
  prefix,
  onSaved,
  showDelete = true,
  title,
  showDrift = false,
  inlineSaveBar = false,
}: FieldFormProps) {
  const configDraft = useConfigDraft();
  const [fields, setFields] = useState<Field[]>([]);
  const [drift, setDrift] = useState<DriftEntry[]>([]);
  const [draft, setDraft] = useState<Record<string, string>>({});
  const [fieldErrors, setFieldErrors] = useState<
    Record<string, ConfigApiError>
  >({});
  const [topError, setTopError] = useState<string | null>(null);
  const [savedAt, setSavedAt] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [schema, setSchema] = useState<Record<string, unknown> | undefined>(
    undefined,
  );

  useEffect(() => {
    let cancelled = false;
    void fetchConfigSchema().then((s) => {
      if (!cancelled) setSchema(s);
    });
    return () => {
      cancelled = true;
    };
  }, []);

  const reload = async () => {
    setLoading(true);
    setTopError(null);
    try {
      const resp = await listProps(prefix);
      const live = new Map(resp.entries.map((e) => [e.path, e]));
      const next = managedFields(prefix).flatMap((f) => {
        const entry = live.get(f.path) ?? f.whenUnset;
        return entry ? [{ ...f, entry }] : [];
      });
      setFields(next);
      setDrift(showDrift ? (resp.drifted ?? []) : []);
      setDraft(
        Object.fromEntries(
          next.map((f) => [
            f.path,
            configDraft.drafts[f.path]?.input ?? defaultInputValue(f.entry),
          ]),
        ),
      );
    } catch (e) {
      setTopError(
        e instanceof ApiError
          ? `[${e.envelope.code}] ${e.envelope.message}`
          : `${t('fieldform.load_failed_prefix')}${prefix}: ${e instanceof Error ? e.message : String(e)}`,
      );
    } finally {
      setLoading(false);
    }
  };

  // biome-ignore lint/correctness/useExhaustiveDependencies: reload intentionally runs only when the section prefix or drift toggle changes, not on draft edits
  useEffect(() => {
    void reload();
  }, [prefix, showDrift]);

  const handleSave = async () => {
    const ops = fields.flatMap(({ path, entry }): PatchOp[] => {
      if (configDraft.tombstones.has(path)) return [{ op: 'remove', path }];
      const raw = draft[path] ?? '';
      return isChanged(entry, raw)
        ? [{ op: 'replace', path, value: parseInput(entry, raw) }]
        : [];
    });
    if (ops.length === 0) return;
    setSaving(true);
    setSavedAt(null);
    setTopError(null);
    setFieldErrors({});
    try {
      const resp = await patchConfig(ops);
      setSavedAt(
        `${t('fieldform.saved_prefix')}${resp.results.length}${t('fieldform.saved_suffix')}`,
      );
      configDraft.discardSection(prefix);
      await reload();
      onSaved?.();
    } catch (e) {
      let message = e instanceof Error ? e.message : String(e);
      if (e instanceof ApiError) {
        const env = e.envelope as ConfigApiError;
        message = `[${env.code}] ${env.message}`;
        if (env.path) {
          setFieldErrors({ [env.path]: env });
          message += ` (${t('fieldform.field_label')}: ${env.path})`;
        }
      }
      setTopError(`${t('fieldform.save_failed_prefix')}${message}`);
    } finally {
      setSaving(false);
    }
  };

  const applyFieldValue = ({ path, entry }: Field, v: string) => {
    setDraft((d) => ({ ...d, [path]: v }));
    if (isChanged(entry, v))
      configDraft.setDraft(path, v, parseInput(entry, v));
    else configDraft.clearDraft(path);
  };

  // The entity's own `enabled` switch sits in the title row and saves at once.
  const enabledField = fields.find(
    (f) => f.path === `${prefix}.enabled` && f.entry.kind === 'bool',
  );
  // The four tool lists are edited together in one grid.
  const lists = PERMISSION_LISTS.map((name) =>
    fields.find((f) => f.name === name),
  );
  const [allowed, excluded, auto, ask] = lists;
  const grid =
    allowed && excluded && auto && ask
      ? { allowed, excluded, auto, ask }
      : null;
  const rows = fields.filter(
    (f) => f !== enabledField && !(grid && lists.includes(f)),
  );

  const unsavedCount = useMemo(
    () =>
      fields.filter(
        ({ path, entry }) =>
          configDraft.tombstones.has(path) ||
          isChanged(entry, draft[path] ?? ''),
      ).length,
    [fields, draft, configDraft.tombstones],
  );

  useEffect(() => {
    if (unsavedCount === 0) return;
    const handler = (e: BeforeUnloadEvent) => {
      e.preventDefault();
      e.returnValue = '';
    };
    window.addEventListener('beforeunload', handler);
    return () => window.removeEventListener('beforeunload', handler);
  }, [unsavedCount]);

  if (loading) {
    return (
      <div className="flex items-center justify-center py-12">
        <div
          className="h-8 w-8 border-2 rounded-full animate-spin"
          style={{
            borderColor: 'var(--pc-border)',
            borderTopColor: 'var(--pc-accent)',
          }}
        />
      </div>
    );
  }

  return (
    <div
      className={
        inlineSaveBar
          ? 'flex flex-col'
          : 'flex flex-col gap-4 pb-20 flex-1 min-h-full'
      }
    >
      {/* flex-1 + min-h-full keep the sticky save bar at the bottom of the
          viewport when the form is short. */}
      {(title || enabledField) && (
        <div className="flex items-center justify-between gap-3 flex-wrap">
          <h2
            className="text-lg font-semibold"
            style={{ color: 'var(--pc-text-primary)' }}
          >
            {title}
          </h2>
          {enabledField && (
            <EntityEnabledToggle
              prefix={prefix}
              enabled={String(enabledField.entry.value) === 'true'}
              onChange={(next) => {
                const seen = {
                  ...enabledField.entry,
                  value: next,
                  populated: true,
                };
                setFields((prev) =>
                  prev.map((f) =>
                    f.path === enabledField.path ? { ...f, entry: seen } : f,
                  ),
                );
                setDraft((d) => ({ ...d, [enabledField.path]: String(next) }));
              }}
            />
          )}
        </div>
      )}

      {fields.length === 0 ? (
        <div
          className="surface-panel p-6 text-center text-sm"
          style={{ color: 'var(--pc-text-muted)' }}
        >
          {topError ?? (
            <>
              {t('fieldform.no_fields_under')}{' '}
              <code style={{ color: 'var(--pc-text-faint)' }}>{prefix}</code>.
            </>
          )}
        </div>
      ) : (
        <form
          className="surface-panel divide-y"
          style={{ borderColor: 'var(--pc-border)' }}
          onSubmit={(e) => {
            e.preventDefault();
            void handleSave();
          }}
        >
          {rows.map((f) => (
            <FieldRow
              key={f.path}
              field={f}
              value={draft[f.path] ?? ''}
              onChange={(v) => applyFieldValue(f, v)}
              tombstoned={configDraft.tombstones.has(f.path)}
              onUndoTombstone={() => configDraft.unstageTombstone(f.path)}
              error={fieldErrors[f.path]}
              onDelete={
                showDelete && f.entry !== f.whenUnset
                  ? () => configDraft.stageTombstone(f.path)
                  : undefined
              }
              description={descriptionForPath(schema, f.path)}
              drift={drift.find((d) => d.path === f.path) ?? null}
            />
          ))}
        </form>
      )}

      {grid && (
        <div
          className="surface-panel p-4"
          style={{ borderColor: 'var(--pc-border)' }}
        >
          <h3
            className="text-sm font-semibold mb-3"
            style={{ color: 'var(--pc-text-primary)' }}
          >
            {t('fieldform.tool_permissions_title')}
          </h3>
          <ToolPermissionGrid
            id={prefix}
            level={profileLevelFromDraft(draft, prefix)}
            value={{
              allowedTools: parseArrayRows(draft[grid.allowed.path] ?? ''),
              excludedTools: parseArrayRows(draft[grid.excluded.path] ?? ''),
              autoApprove: parseArrayRows(draft[grid.auto.path] ?? ''),
              alwaysAsk: parseArrayRows(draft[grid.ask.path] ?? ''),
            }}
            onChange={(next: ToolPermissionGridValue) => {
              applyFieldValue(grid.allowed, JSON.stringify(next.allowedTools));
              applyFieldValue(
                grid.excluded,
                JSON.stringify(next.excludedTools),
              );
              applyFieldValue(grid.auto, JSON.stringify(next.autoApprove));
              applyFieldValue(grid.ask, JSON.stringify(next.alwaysAsk));
            }}
          />
        </div>
      )}

      {fields.length > 0 && (
        <div
          className={
            inlineSaveBar
              ? 'px-3 py-2 mt-2 rounded-md'
              : 'sticky bottom-0 left-0 right-0 -mx-6 px-6 py-3 border-t backdrop-blur z-10'
          }
          style={{
            borderColor: 'var(--pc-border)',
            background: inlineSaveBar
              ? 'var(--pc-bg-elevated)'
              : 'color-mix(in srgb, var(--pc-bg-base) 88%, transparent)',
          }}
        >
          <div className="flex items-center justify-between gap-3">
            <div className="flex-1 min-w-0 text-sm">
              {topError ? (
                <span style={{ color: 'var(--color-status-error)' }}>
                  ⚠ {topError}
                </span>
              ) : savedAt ? (
                <span style={{ color: 'var(--color-status-success)' }}>
                  ✓ {savedAt}
                </span>
              ) : unsavedCount > 0 ? (
                <span style={{ color: 'var(--pc-text-secondary)' }}>
                  {unsavedCount}{' '}
                  {unsavedCount === 1
                    ? t('fieldform.unsaved_change')
                    : t('fieldform.unsaved_changes')}
                </span>
              ) : (
                <span style={{ color: 'var(--pc-text-faint)' }}>
                  {t('fieldform.no_unsaved_changes')}
                </span>
              )}
            </div>
            <Button
              variant="primary"
              size="md"
              onClick={() => void handleSave()}
              disabled={saving || unsavedCount === 0}
              className="flex-shrink-0"
            >
              <Save className="h-4 w-4" />
              {saving ? t('fieldform.saving') : t('common.save')}
            </Button>
          </div>
        </div>
      )}
    </div>
  );
}

interface FieldRowProps {
  field: Field;
  value: string;
  onChange: (v: string) => void;
  error: ConfigApiError | undefined;
  onDelete?: () => void;
  /** The field's schema documentation. */
  description: string | null;
  drift: DriftEntry | null;
  /** Staged for removal; the row offers Undo instead of an input. */
  tombstoned: boolean;
  onUndoTombstone: () => void;
}

function FieldRow({
  field,
  value,
  onChange,
  error,
  onDelete,
  description,
  drift,
  tombstoned,
  onUndoTombstone,
}: FieldRowProps) {
  const { path, name, entry } = field;
  const badge = requirement(field);
  // The server's message wins over the local hint.
  const hint = error ? null : validationHint(field, value);

  if (tombstoned) {
    return (
      <div className="px-4 py-3 flex items-center justify-between gap-3 opacity-70">
        <div className="min-w-0 flex-1">
          <code
            className="text-xs font-mono line-through break-all"
            style={{ color: 'var(--pc-text-muted)' }}
          >
            {path}
          </code>
          <p
            className="text-xs mt-0.5"
            style={{ color: 'var(--pc-text-muted)' }}
          >
            {t('fieldform.staged_for_removal')}
          </p>
        </div>
        <button
          type="button"
          onClick={onUndoTombstone}
          className="btn-secondary text-xs px-2 py-1 flex-shrink-0"
        >
          {t('fieldform.undo')}
        </button>
      </div>
    );
  }

  return (
    <div className="px-4 py-3">
      <div className="flex items-start justify-between gap-3">
        <div className="flex-1 min-w-0">
          <label
            className="block text-sm font-medium font-sans break-words"
            style={{ color: 'var(--pc-text-primary)' }}
            htmlFor={path}
          >
            {fieldLabel(name)}
            {badge && (
              <Badge
                tone={badge.required ? 'warn' : 'neutral'}
                className="ml-2 uppercase tracking-wide"
              >
                {badge.label}
              </Badge>
            )}
            {entry.is_secret && (
              <span className="ml-2 text-xs font-sans text-pc-text-muted">
                🔒{' '}
                {entry.populated
                  ? t('fieldform.secret_set')
                  : t('fieldform.secret_unset')}
              </span>
            )}
          </label>
          <code
            className="block text-[11px] font-mono break-all mt-0.5"
            style={{ color: 'var(--pc-text-faint)' }}
          >
            {path}
          </code>
          {description && (
            <p
              className="text-xs mt-0.5"
              style={{ color: 'var(--pc-text-secondary)' }}
            >
              {description}
            </p>
          )}
          {drift && <DriftDiff drift={drift} />}
        </div>
        {onDelete && (
          <button
            type="button"
            onClick={onDelete}
            title={t('fieldform.reset_to_default')}
            className="btn-icon flex-shrink-0"
          >
            <Trash2 className="h-4 w-4" />
          </button>
        )}
      </div>

      <div
        className={
          hint
            ? 'mt-2 space-y-1.5 rounded-[var(--radius-md)] ring-1 ring-status-error p-1.5 -m-1.5'
            : 'mt-2 space-y-1.5'
        }
        aria-invalid={hint ? true : undefined}
      >
        <FieldInput field={field} value={value} onChange={onChange} />
        {hint && (
          <p className="text-xs text-status-error" role="alert">
            {hint}
          </p>
        )}
        {error && (
          <p
            className="mt-1 text-sm"
            style={{ color: 'var(--color-status-error)' }}
          >
            <span className="font-mono text-xs">{error.code}</span>:{' '}
            {error.message}
          </p>
        )}
      </div>
    </div>
  );
}

function FieldInput({
  field,
  value,
  onChange,
}: {
  field: Field;
  value: string;
  onChange: (v: string) => void;
}) {
  const { path, name, source, entry } = field;
  const isModel = path.startsWith('providers.models.') && name === 'model';
  const catalog = useProviderModels(path, isModel);
  const aliases = useAliases(source);

  if (entry.is_secret) {
    return (
      <SecretField
        inputId={path}
        populated={entry.populated}
        value={value}
        onChange={onChange}
      />
    );
  }
  if (entry.kind === 'bool') {
    return (
      <BoolSwitch
        id={path}
        value={value === 'true'}
        onChange={(next) => onChange(next ? 'true' : 'false')}
      />
    );
  }
  if (entry.kind === 'enum' && entry.enum_variants?.length) {
    return (
      <Select
        id={path}
        value={value}
        onChange={onChange}
        aria-label={fieldLabel(name)}
        options={[
          { value: '', label: '—' },
          ...entry.enum_variants.map((v) => ({ value: v, label: v })),
        ]}
      />
    );
  }
  if (entry.kind === 'string-array') {
    return (
      <ArrayFieldEditor
        inputId={path}
        value={value}
        onChange={onChange}
        isOptional={isOptionalArray(entry.type_hint)}
        suggestions={aliases ?? undefined}
      />
    );
  }
  if (source) {
    // Free text stays allowed, so an alias that is not listed is never dropped.
    const entity = SOURCE_ENTITY[source];
    const link = entity && value ? entityConfigPath(entity, value) : null;
    return (
      <div className="flex items-center gap-2">
        <ComboBox
          id={path}
          className="flex-1"
          value={value}
          onChange={onChange}
          options={aliases ?? []}
          openOnFocus
          placeholder={
            aliases === null
              ? t('fieldform.alias_loading')
              : t('fieldform.alias_pick_or_type')
          }
          aria-label={fieldLabel(name)}
        />
        {link && (
          <Link
            to={link}
            title={`${t('fieldform.edit_in_source_prefix')}${value}${t('fieldform.edit_in_source_suffix')}`}
            className="btn-icon flex-shrink-0"
          >
            <ExternalLink className="h-4 w-4" />
          </Link>
        )}
      </div>
    );
  }
  if (isModel && !catalog?.failed) {
    return (
      <ComboBox
        id={path}
        value={value}
        onChange={onChange}
        options={catalog?.models ?? []}
        openOnFocus
        placeholder={
          catalog
            ? t('fieldform.model_combo_placeholder')
            : t('fieldform.fetching_models_placeholder')
        }
        emptyText={t('fieldform.model_combo_empty')}
        aria-label={t('fieldform.model_aria')}
      />
    );
  }
  return (
    <>
      <input
        id={path}
        type={
          entry.kind === 'integer' || entry.kind === 'float' ? 'number' : 'text'
        }
        value={value}
        onChange={(e) => onChange(e.target.value)}
        className="input-electric w-full px-3 py-2 text-sm"
        placeholder={
          isModel
            ? t('fieldform.model_input_unreachable_placeholder')
            : path.startsWith('skill_bundles.') && name === 'directory'
              ? `shared/skills/${path.split('.')[1]}/ ${t('fieldform.dir_default_leave_empty')}`
              : undefined
        }
      />
      {isModel && (
        <p className="text-xs" style={{ color: 'var(--pc-text-muted)' }}>
          {t('fieldform.model_catalog_unreachable_help')}{' '}
          <code>{modelFallbackExample(path)}</code>).
        </p>
      )}
    </>
  );
}

interface ArrayFieldEditorProps {
  inputId: string;
  value: string;
  onChange: (next: string) => void;
  isOptional: boolean;
  /** Known values offered on each row. */
  suggestions?: string[];
}

// Per-row chip editor for `Vec<String>` / `Option<Vec<String>>` fields with
// a "Rows / Text" toggle. Both views share the same underlying value (a
// JSON array string) so toggling preserves edits. Trim + drop-empty runs
// at save time in `parseArrayDraft`, not on every keystroke — typing a
// space inside a chip shouldn't truncate the entry.
function ArrayFieldEditor({
  inputId,
  value,
  onChange,
  isOptional,
  suggestions,
}: ArrayFieldEditorProps) {
  const [mode, setMode] = useState<'rows' | 'text'>('rows');
  const rows = useMemo(() => parseArrayRows(value), [value]);

  const writeRows = (next: string[]) => {
    onChange(JSON.stringify(next));
  };

  const setRow = (index: number, next: string) => {
    writeRows(rows.map((r, i) => (i === index ? next : r)));
  };

  const removeRow = (index: number) => {
    writeRows(rows.filter((_, i) => i !== index));
  };

  const addRow = () => {
    writeRows([...rows, '']);
  };

  return (
    <div className="space-y-2">
      <div className="flex items-center justify-between gap-2">
        <span className="text-xs" style={{ color: 'var(--pc-text-faint)' }}>
          {rows.length}{' '}
          {rows.length === 1 ? t('fieldform.entry') : t('fieldform.entries')}
          {isOptional && rows.length === 0
            ? t('fieldform.saves_as_null')
            : null}
        </span>
        <div
          className="inline-flex rounded-md overflow-hidden border text-xs"
          style={{ borderColor: 'var(--pc-border)' }}
        >
          <button
            type="button"
            onClick={() => setMode('rows')}
            className="px-2 py-1 inline-flex items-center gap-1"
            style={{
              background:
                mode === 'rows'
                  ? 'var(--pc-bg-surface-elevated)'
                  : 'transparent',
              color:
                mode === 'rows'
                  ? 'var(--pc-text-primary)'
                  : 'var(--pc-text-muted)',
            }}
            aria-pressed={mode === 'rows'}
          >
            <ListIcon className="h-3 w-3" /> {t('fieldform.mode_rows')}
          </button>
          <button
            type="button"
            onClick={() => setMode('text')}
            className="px-2 py-1 inline-flex items-center gap-1"
            style={{
              background:
                mode === 'text'
                  ? 'var(--pc-bg-surface-elevated)'
                  : 'transparent',
              color:
                mode === 'text'
                  ? 'var(--pc-text-primary)'
                  : 'var(--pc-text-muted)',
            }}
            aria-pressed={mode === 'text'}
          >
            <TypeIcon className="h-3 w-3" /> {t('fieldform.mode_text')}
          </button>
        </div>
      </div>

      {mode === 'rows' ? (
        <>
          {rows.length === 0 ? (
            <p
              className="text-xs italic px-1 py-2"
              style={{ color: 'var(--pc-text-faint)' }}
            >
              {t('fieldform.no_entries_add_one')}
            </p>
          ) : (
            <ul className="space-y-1.5" id={inputId}>
              {rows.map((row, i) => (
                <li key={i} className="flex items-center gap-2">
                  {suggestions && suggestions.length > 0 ? (
                    // Discoverable dropdown (caret + filterable listbox) instead
                    // of a native <datalist>, which showed no affordance. Free
                    // text is still accepted for values not in the list.
                    <ComboBox
                      className="flex-1"
                      value={row}
                      onChange={(v) => setRow(i, v)}
                      options={suggestions}
                      openOnFocus
                      placeholder={t('fieldform.value_combo_placeholder')}
                      emptyText={t('fieldform.value_combo_empty')}
                    />
                  ) : (
                    <input
                      type="text"
                      value={row}
                      onChange={(e) => setRow(i, e.target.value)}
                      className="input-electric flex-1 px-3 py-1.5 text-sm"
                      placeholder={t('fieldform.empty')}
                    />
                  )}
                  <button
                    type="button"
                    onClick={() => removeRow(i)}
                    title={t('fieldform.remove_entry')}
                    className="btn-icon flex-shrink-0"
                  >
                    <Trash2 className="h-4 w-4" />
                  </button>
                </li>
              ))}
            </ul>
          )}
          <button
            type="button"
            onClick={addRow}
            className="btn-secondary text-xs px-3 py-1.5 inline-flex items-center gap-1"
          >
            <Plus className="h-3 w-3" /> {t('fieldform.add')}
          </button>
        </>
      ) : (
        <textarea
          id={inputId}
          rows={Math.max(3, Math.min(rows.length + 1, 10))}
          value={value}
          onChange={(e) => onChange(e.target.value)}
          className="input-electric w-full px-3 py-2 text-sm font-mono resize-y"
          placeholder='["value1", "value2"]'
        />
      )}
    </div>
  );
}

// Per-field drift indicator: small inline pill showing in-memory vs
// on-disk values side by side. Secret-marked paths surface only the
// fact of drift — values never leave the server (server-side hash
// compare in `compute_drift`).
function DriftDiff({ drift }: { drift: DriftEntry }) {
  if (drift.secret) {
    return (
      <p
        className="text-xs mt-1 inline-flex items-center gap-1"
        style={{ color: 'var(--color-status-warning, #f5b400)' }}
      >
        ⚠ {t('fieldform.drift_secret_differs')}
      </p>
    );
  }
  const inMem = formatDriftValue(drift.in_memory_value);
  const onDisk = formatDriftValue(drift.on_disk_value);
  return (
    <div
      className="text-xs mt-1 flex flex-wrap gap-x-3 gap-y-0.5"
      style={{ color: 'var(--color-status-warning, #f5b400)' }}
    >
      <span>
        {t('fieldform.drift_in_memory')}{' '}
        <code style={{ color: 'var(--pc-text-secondary)' }}>{inMem}</code>
      </span>
      <span>
        {t('fieldform.drift_on_disk')}{' '}
        <code style={{ color: 'var(--pc-text-secondary)' }}>{onDisk}</code>
      </span>
    </div>
  );
}

function formatDriftValue(value: unknown): string {
  if (value === null || value === undefined) return '<unset>';
  if (typeof value === 'string') return value;
  try {
    return JSON.stringify(value);
  } catch {
    return String(value);
  }
}

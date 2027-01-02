import {
  ApiError,
  patchConfig,
  putPersonalityFile,
  reloadDaemon,
  type PatchOp,
} from './api';

export interface CatalogProvider {
  name: string;
  label?: string;
  local: boolean;
}

const LOCAL_MODEL_PROVIDERS = new Set([
  'ollama',
  'llama_cpp',
  'lm_studio',
  'vllm',
  'sglang',
  'tachi',
  'local',
]);

export function isLocalModelProviderName(name: string): boolean {
  return LOCAL_MODEL_PROVIDERS.has(name.trim().toLowerCase());
}

/**
 * Extract sorted unique `<family>.<alias>` refs from `GET /api/config/list?prefix=providers.models`.
 */
export function extractProviderRefsFromProps(
  entries: ReadonlyArray<{ path: string }>,
): string[] {
  const refs = new Set<string>();
  for (const entry of entries) {
    if (!entry.path.startsWith('providers.models.')) continue;
    const parts = entry.path.slice('providers.models.'.length).split('.');
    if (parts.length >= 2 && parts[0] && parts[1]) {
      refs.add(`${parts[0]}.${parts[1]}`);
    }
  }
  return Array.from(refs).sort();
}

export type QuickstartStepIndex = 0 | 1 | 2 | 3;

export type ProviderMode = 'create' | 'existing';
export type RiskMode = 'create' | 'existing';
export type RiskPresetKey = 'locked_down' | 'balanced' | 'yolo';

export interface RiskPresetDefinition {
  key: RiskPresetKey;
  label: string;
  badge?: string;
  summary: string;
  patchFields: Record<string, unknown>;
}

/**
 * Mirrors `RISK_PRESETS` in `crates/reiclaw-runtime/src/quickstart/presets.rs`.
 */
export const RISK_PRESETS: readonly RiskPresetDefinition[] = [
  {
    key: 'locked_down',
    label: 'Locked Down',
    summary:
      'Tightest defaults. Workspace-only filesystem access, approval required for medium and high risk, sandbox enabled.',
    patchFields: {
      level: 'supervised',
      workspace_only: true,
      require_approval_for_medium_risk: true,
      block_high_risk_commands: true,
      sandbox_enabled: true,
    },
  },
  {
    key: 'balanced',
    label: 'Balanced',
    badge: 'Recommended',
    summary:
      'Trusted daily driver. Supervised, workspace-scoped with sensitive paths blocked, sandbox on, high-risk commands blocked.',
    patchFields: {
      level: 'supervised',
      workspace_only: true,
      allowed_commands: ['*'],
      require_approval_for_medium_risk: false,
      block_high_risk_commands: true,
      sandbox_enabled: true,
    },
  },
  {
    key: 'yolo',
    label: 'YOLO',
    summary:
      'Full autonomy. No approval gates, no command denylist, no workspace scoping. Use only on machines you control.',
    patchFields: {
      level: 'full',
      workspace_only: false,
      allowed_commands: ['*'],
      forbidden_paths: [],
      require_approval_for_medium_risk: false,
      block_high_risk_commands: false,
      auto_approve: ['*'],
      sandbox_enabled: false,
    },
  },
];

export interface QuickstartDraft {
  // Step 1: Model Provider
  providerMode: ProviderMode;
  existingProvider: string;
  providerType: string;
  providerAlias: string;
  apiKey: string;
  endpointUri: string;
  model: string;

  // Step 2: Safety & Memory
  riskMode: RiskMode;
  existingRiskProfile: string;
  riskPreset: RiskPresetKey;
  memoryBackend: string;

  // Step 3: Agent Identity
  agentAlias: string;
  systemPrompt: string;
}

export type FieldErrors = Record<string, string>;

export interface ApplyQuickstartDeps {
  patchConfig: typeof patchConfig;
  putPersonalityFile: typeof putPersonalityFile;
  reloadDaemon: typeof reloadDaemon;
  waitForHealth: (timeoutMs?: number) => Promise<void>;
}

export type ApplyStage =
  | 'provider'
  | 'profiles'
  | 'memory'
  | 'agent'
  | 'personality'
  | 'reload'
  | 'health';

export interface ApplyQuickstartResult {
  agentAlias: string;
  providerRef: string;
  riskProfile: string;
  runtimeProfile: string;
  memoryBackend: string;
  savedConfig: boolean;
}

/**
 * Alias syntax enforced by ReiClaw config sections:
 * lowercase letters, digits, single underscores; 1-63 chars;
 * no leading/trailing/double underscores, dots, hyphens, or spaces.
 */
const ALIAS_PATTERN = /^[a-z0-9](?:[a-z0-9]|_(?=[a-z0-9]))*$/;

export function validateAlias(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) {
    return 'Alias is required.';
  }
  if (trimmed.length > 63 || !ALIAS_PATTERN.test(trimmed)) {
    return 'Use lowercase letters, digits, or single underscores only (1–63 chars; no hyphens, dots, spaces, or leading/trailing underscores).';
  }
  return null;
}

export function isProviderLocal(
  providerType: string,
  catalog: readonly CatalogProvider[],
): boolean {
  const match = catalog.find((p) => p.name === providerType);
  if (match) return match.local;
  return isLocalModelProviderName(providerType);
}

export function resolveProviderRef(draft: QuickstartDraft): string {
  if (draft.providerMode === 'existing') {
    return draft.existingProvider.trim();
  }
  return `${draft.providerType.trim()}.${draft.providerAlias.trim()}`;
}

export function resolveRiskAlias(draft: QuickstartDraft): string {
  if (draft.riskMode === 'existing') {
    return draft.existingRiskProfile.trim();
  }
  return draft.riskPreset;
}

export function resolveRuntimeAlias(
  draft: QuickstartDraft,
  catalog: readonly CatalogProvider[],
  existingRuntimeProfiles: readonly string[],
): { alias: string; needsCreate: boolean } {
  const providerType =
    draft.providerMode === 'existing'
      ? draft.existingProvider.split('.')[0] ?? ''
      : draft.providerType;
  const preferred = isProviderLocal(providerType, catalog)
    ? 'local_small'
    : 'unbounded';
  if (existingRuntimeProfiles.includes(preferred)) {
    return { alias: preferred, needsCreate: false };
  }
  const firstExisting = existingRuntimeProfiles[0];
  if (firstExisting) {
    return { alias: firstExisting, needsCreate: false };
  }
  return { alias: preferred, needsCreate: true };
}

export function validateProviderStep(
  draft: QuickstartDraft,
  catalog: readonly CatalogProvider[],
): FieldErrors {
  const errors: FieldErrors = {};

  if (draft.providerMode === 'existing') {
    if (!draft.existingProvider.trim()) {
      errors.existingProvider = 'Select an existing model provider or switch to Create New.';
    }
    return errors;
  }

  if (!draft.providerType.trim()) {
    errors.providerType = 'Choose a model provider.';
  }

  const aliasErr = validateAlias(draft.providerAlias);
  if (aliasErr) {
    errors.providerAlias = aliasErr;
  }

  const local = isProviderLocal(draft.providerType, catalog);
  if (!local && !draft.apiKey.trim()) {
    errors.apiKey = 'An API key is required for remote model providers.';
  }

  if (!draft.model.trim()) {
    errors.model = 'Choose or enter a model identifier.';
  }

  return errors;
}

export function validateSafetyStep(draft: QuickstartDraft): FieldErrors {
  const errors: FieldErrors = {};

  if (draft.riskMode === 'existing') {
    if (!draft.existingRiskProfile.trim()) {
      errors.existingRiskProfile = 'Select an existing risk profile or switch to Create New.';
    }
  } else if (!RISK_PRESETS.some((p) => p.key === draft.riskPreset)) {
    errors.riskPreset = 'Choose a risk profile preset.';
  }

  if (!draft.memoryBackend.trim()) {
    errors.memoryBackend = 'Choose a memory backend.';
  }

  return errors;
}

export function validateIdentityStep(
  draft: QuickstartDraft,
  existingAgents: readonly string[],
): FieldErrors {
  const errors: FieldErrors = {};
  const trimmed = draft.agentAlias.trim();

  const aliasErr = validateAlias(trimmed);
  if (aliasErr) {
    errors.agentAlias = aliasErr;
    return errors;
  }

  if (trimmed === 'default') {
    errors.agentAlias =
      'The alias "default" is reserved. Choose a name like "personal" or "assistant".';
    return errors;
  }

  if (existingAgents.includes(trimmed)) {
    errors.agentAlias = `An agent named "${trimmed}" already exists. Choose a different alias.`;
  }

  return errors;
}

export function formatQuickstartError(err: unknown): string {
  if (err instanceof ApiError) {
    const pathSuffix = err.envelope.path ? ` (${err.envelope.path})` : '';
    return `[${err.envelope.code}] ${err.envelope.message}${pathSuffix}`;
  }
  if (err instanceof Error) {
    return err.message;
  }
  return String(err);
}

export async function waitForGatewayHealth(timeoutMs = 30_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 500));
    try {
      const response = await fetch('/health', { cache: 'no-store' });
      if (response.ok) {
        return;
      }
    } catch {
      // Expected briefly while the daemon listener rebinds during reload.
    }
  }
  throw new Error(
    `Daemon did not become ready within ${Math.round(timeoutMs / 1000)}s after reload.`,
  );
}

const defaultDeps: ApplyQuickstartDeps = {
  patchConfig,
  putPersonalityFile,
  reloadDaemon,
  waitForHealth: waitForGatewayHealth,
};

/**
 * Persists the Quickstart wizard selections through existing authenticated
 * config endpoints, reloads the daemon, and waits for `/health`.
 */
export async function applyQuickstartConfig(
  draft: QuickstartDraft,
  options: {
    catalog: readonly CatalogProvider[];
    existingRiskProfiles: readonly string[];
    existingRuntimeProfiles: readonly string[];
    onStage?: (stage: ApplyStage) => void;
    deps?: Partial<ApplyQuickstartDeps>;
  },
): Promise<ApplyQuickstartResult> {
  const deps: ApplyQuickstartDeps = { ...defaultDeps, ...options.deps };
  const onStage = options.onStage;

  const providerRef = resolveProviderRef(draft);
  const riskAlias = resolveRiskAlias(draft);
  const runtimeChoice = resolveRuntimeAlias(
    draft,
    options.catalog,
    options.existingRuntimeProfiles,
  );
  const agentAlias = draft.agentAlias.trim();
  const memoryBackend = draft.memoryBackend.trim();

  // 1. Model provider (only when creating new)
  if (draft.providerMode === 'create') {
    onStage?.('provider');
    const providerType = draft.providerType.trim();
    const providerAlias = draft.providerAlias.trim();

    const providerPrefix = `providers.models.${providerType}.${providerAlias}`;
    const providerOps: PatchOp[] = [
      { op: 'replace', path: `${providerPrefix}.model`, value: draft.model.trim() },
    ];
    if (draft.apiKey.trim()) {
      providerOps.push({
        op: 'replace',
        path: `${providerPrefix}.api_key`,
        value: draft.apiKey.trim(),
      });
    }
    if (draft.endpointUri.trim()) {
      providerOps.push({
        op: 'replace',
        path: `${providerPrefix}.uri`,
        value: draft.endpointUri.trim(),
      });
    }
    await deps.patchConfig(providerOps);
  }

  // 2. Risk & runtime profiles
  onStage?.('profiles');
  if (draft.riskMode === 'create') {
    const preset = RISK_PRESETS.find((p) => p.key === draft.riskPreset);
    if (!preset) {
      throw new Error(`Unknown risk preset "${draft.riskPreset}".`);
    }
    const riskOps: PatchOp[] = Object.entries(preset.patchFields).map(
      ([field, value]) => ({
        op: 'replace',
        path: `risk_profiles.${preset.key}.${field}`,
        value,
      }),
    );
    await deps.patchConfig(riskOps);
  }

  if (runtimeChoice.needsCreate) {
    await deps.patchConfig([
      {
        op: 'replace',
        path: `runtime_profiles.${runtimeChoice.alias}.agentic`,
        value: true,
      },
    ]);
  }

  // 3. Memory backend
  onStage?.('memory');
  await deps.patchConfig([
    { op: 'replace', path: 'memory.backend', value: memoryBackend },
  ]);

  // 4. Agent alias + bindings
  onStage?.('agent');
  await deps.patchConfig([
    { op: 'replace', path: `agents.${agentAlias}.enabled`, value: true },
    { op: 'replace', path: `agents.${agentAlias}.model_provider`, value: providerRef },
    { op: 'replace', path: `agents.${agentAlias}.risk_profile`, value: riskAlias },
    {
      op: 'replace',
      path: `agents.${agentAlias}.runtime_profile`,
      value: runtimeChoice.alias,
    },
  ]);

  // 5. Optional system prompt -> SOUL.md
  const trimmedPrompt = draft.systemPrompt.trim();
  if (trimmedPrompt) {
    onStage?.('personality');
    await deps.putPersonalityFile('SOUL.md', trimmedPrompt, null, agentAlias);
  }

  // 6. Reload daemon so gateway exits needs_quickstart mode
  onStage?.('reload');
  await deps.reloadDaemon();

  onStage?.('health');
  await deps.waitForHealth();

  return {
    agentAlias,
    providerRef,
    riskProfile: riskAlias,
    runtimeProfile: runtimeChoice.alias,
    memoryBackend,
    savedConfig: true,
  };
}

// The settings this client edits: who answers, with which model, what it may do,
// what it remembers, where notices go and which skills it has. Everything else
// belongs in config.toml or `rei config` (ADR-026 Amendment 2).

import type { ListResponseEntry } from './api';

// Each section's fields in form order. A value names the aliases the field
// refers to, as `/api/config/resolve-alias-source` calls them.
const FIELDS: Record<string, Record<string, string | null>> = {
  agents: {
    enabled: null,
    model_provider: 'model_providers',
    persona: 'personas',
    card: 'cards',
    affect_mode: null,
    risk_profile: 'risk_profiles',
    runtime_profile: 'runtime_profiles',
    skill_bundles: 'skill_bundles',
    recall: null,
  },
  'providers.models': {
    model: null,
    api_key: null,
    uri: null,
    fallback: 'model_providers',
    max_tokens: null,
    context_window: null,
  },
  risk_profiles: {
    level: null,
    workspace_only: null,
    allowed_roots: null,
    forbidden_paths: null,
    allowed_commands: null,
    require_approval_for_medium_risk: null,
    block_high_risk_commands: null,
    allowed_tools: null,
    excluded_tools: null,
    auto_approve: null,
    always_ask: null,
  },
  // The backend is chosen in the picker above the form.
  memory: {
    auto_save: null,
    search_mode: null,
    embedding_provider: null,
    embedding_model: null,
    embedding_api_key: null,
    conversation_retention_days: null,
  },
  tasks: {
    'reminder_target.bridge': null,
    'reminder_target.recipient': null,
    'reminder_target.thread_id': null,
  },
  tachi: {
    enabled: null,
    endpoint: null,
    project: null,
    'result_notification.bridge': null,
    'result_notification.recipient': null,
    'result_notification.thread_id': null,
  },
  skill_bundles: { directory: null, include: null, exclude: null },
};

// Model prices are edited next to the provider that charges them.
const MODEL_RATES = 'cost.rates.providers.models';
const RATE_FIELDS = {
  input_per_mtok: null,
  output_per_mtok: null,
  cached_input_per_mtok: null,
};

export const MANAGED_SECTIONS: readonly string[] = Object.keys(FIELDS);

/** Keep the managed sections, in the order above. */
export function managedSections<T extends { key: string }>(sections: T[]): T[] {
  return MANAGED_SECTIONS.flatMap((key) =>
    sections.filter((s) => s.key === key),
  );
}

export interface ManagedField {
  path: string;
  /** Path inside the entity, e.g. `reminder_target.bridge`. */
  name: string;
  /** Aliases the field refers to, or `null`. */
  source: string | null;
  /** The server lists no fields for an unset notice destination. Saving bridge
   *  and recipient together creates it. */
  whenUnset?: ListResponseEntry;
}

/** The fields shown for one entity (`agents.main`) or plain section (`tasks`). */
export function managedFields(prefix: string): ManagedField[] {
  const under = (section: string) =>
    prefix === section || prefix.startsWith(`${section}.`);
  const section = MANAGED_SECTIONS.find(under);
  const fields = section
    ? FIELDS[section]
    : under(MODEL_RATES)
      ? RATE_FIELDS
      : {};
  return Object.entries(fields ?? {}).map(([name, source]) => {
    const path = `${prefix}.${name}`;
    if (!/^(tasks\.reminder_target|tachi\.result_notification)\./.test(path)) {
      return { path, name, source };
    }
    const whenUnset = {
      path,
      category: '',
      kind: 'string',
      type_hint: 'Option<String>',
      populated: false,
      is_secret: false,
    };
    return { path, name, source, whenUnset };
  });
}

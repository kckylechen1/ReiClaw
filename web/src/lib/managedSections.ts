// The settings this client edits: who answers, with which model, what it may do,
// what it remembers, where notices go and which skills it has. Everything else
// belongs in config.toml or `rei config` (ADR-026 Amendment 2).
export const MANAGED_SECTIONS: readonly string[] = [
  'agents',
  'providers.models',
  'risk_profiles',
  'memory',
  'tasks',
  'tachi',
  'skill_bundles',
];

/** Keep the managed sections, in the order above. */
export function managedSections<T extends { key: string }>(sections: T[]): T[] {
  return MANAGED_SECTIONS.flatMap((key) => sections.filter((s) => s.key === key));
}

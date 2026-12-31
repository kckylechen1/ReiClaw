import assert from 'node:assert/strict';
import type { CatalogProvider, PatchOp } from './api';
import type { QuickstartDraft } from './quickstart';

// api.ts reads window.location at module initialization time (basePath.ts).
if (typeof globalThis.window === 'undefined') {
  (globalThis as Record<string, unknown>).window = {
    location: { origin: 'http://localhost', pathname: '/' },
  };
}

const {
  applyQuickstartConfig,
  resolveRuntimeAlias,
  validateAlias,
  validateIdentityStep,
  validateProviderStep,
  validateSafetyStep,
} = await import('./quickstart');

const CATALOG: CatalogProvider[] = [
  { name: 'openai', display_name: 'OpenAI', local: false, aliases: [] },
  { name: 'anthropic', display_name: 'Anthropic', local: false, aliases: [] },
  { name: 'ollama', display_name: 'Ollama', local: true, aliases: [] },
];

function makeDraft(overrides: Partial<QuickstartDraft> = {}): QuickstartDraft {
  return {
    providerMode: 'create',
    existingProvider: '',
    providerType: 'openai',
    providerAlias: 'default',
    apiKey: 'sk-test-1234',
    endpointUri: '',
    model: 'gpt-4o',
    riskMode: 'create',
    existingRiskProfile: '',
    riskPreset: 'balanced',
    memoryBackend: 'markdown',
    agentAlias: 'personal',
    systemPrompt: '',
    ...overrides,
  };
}

// 1. Alias validation
assert.equal(validateAlias('personal'), null);
assert.equal(validateAlias('my_agent_1'), null);
assert.ok(validateAlias(''));
assert.ok(validateAlias('My-Agent'));
assert.ok(validateAlias('bad__name'));
assert.ok(validateAlias('_leading'));

// 2. Provider step validation (remote vs local vs existing)
assert.deepEqual(validateProviderStep(makeDraft(), CATALOG), {});

const missingRemoteCreds = validateProviderStep(
  makeDraft({ apiKey: '', model: '' }),
  CATALOG,
);
assert.ok(missingRemoteCreds.apiKey);
assert.ok(missingRemoteCreds.model);

// Local provider does not require an API key
assert.deepEqual(
  validateProviderStep(
    makeDraft({ providerType: 'ollama', apiKey: '', model: 'llama3.2:latest' }),
    CATALOG,
  ),
  {},
);

// Existing provider mode skips credential validation
assert.deepEqual(
  validateProviderStep(
    makeDraft({
      providerMode: 'existing',
      existingProvider: 'openai.default',
      apiKey: '',
      model: '',
    }),
    CATALOG,
  ),
  {},
);
assert.ok(
  validateProviderStep(
    makeDraft({ providerMode: 'existing', existingProvider: '' }),
    CATALOG,
  ).existingProvider,
);

// 3. Safety step validation
assert.deepEqual(validateSafetyStep(makeDraft()), {});
assert.ok(validateSafetyStep(makeDraft({ memoryBackend: '' })).memoryBackend);
assert.ok(
  validateSafetyStep(
    makeDraft({ riskMode: 'existing', existingRiskProfile: '' }),
  ).existingRiskProfile,
);

// 4. Identity step validation (reserved 'default' & duplicate detection)
assert.deepEqual(validateIdentityStep(makeDraft(), ['work']), {});
assert.ok(
  validateIdentityStep(makeDraft({ agentAlias: 'default' }), []).agentAlias,
);
assert.ok(
  validateIdentityStep(makeDraft({ agentAlias: 'work' }), ['work']).agentAlias,
);

// 5. Runtime profile resolution
assert.deepEqual(resolveRuntimeAlias(makeDraft(), CATALOG, []), {
  alias: 'unbounded',
  needsCreate: true,
});
assert.deepEqual(
  resolveRuntimeAlias(makeDraft({ providerType: 'ollama' }), CATALOG, []),
  { alias: 'local_small', needsCreate: true },
);
assert.deepEqual(resolveRuntimeAlias(makeDraft(), CATALOG, ['custom_rt']), {
  alias: 'custom_rt',
  needsCreate: false,
});

// 6. Full apply orchestration (new provider + system prompt + reload)
async function testFullApply() {
  const calls: string[] = [];
  const patches: PatchOp[][] = [];
  const personalityWrites: Array<{ filename: string; content: string; agent?: string }> = [];

  const result = await applyQuickstartConfig(
    makeDraft({ systemPrompt: 'Be concise and helpful.' }),
    {
      catalog: CATALOG,
      existingRiskProfiles: [],
      existingRuntimeProfiles: [],
      deps: {
        selectSectionItem: async (section, key, alias) => {
          calls.push(`select:${section}:${key}${alias ? `:${alias}` : ''}`);
          return { fields_prefix: `${section}.${key}`, created: true };
        },
        patchConfig: async (ops) => {
          calls.push(`patch:${ops.length}`);
          patches.push(ops);
          return { saved: true, results: [], warnings: [] };
        },
        putPersonalityFile: async (filename, content, _mtime, agent) => {
          calls.push(`personality:${filename}:${agent}`);
          personalityWrites.push({ filename, content, agent });
          return { saved: true, filename, mtime_ms: 1, bytes_written: content.length };
        },
        reloadDaemon: async () => {
          calls.push('reload');
          return { success: true, message: 'ok' };
        },
        waitForHealth: async () => {
          calls.push('health');
        },
      },
    },
  );

  assert.equal(result.agentAlias, 'personal');
  assert.equal(result.providerRef, 'openai.default');
  assert.equal(result.riskProfile, 'balanced');
  assert.equal(result.runtimeProfile, 'unbounded');
  assert.deepEqual(calls, [
    'select:providers.models:openai:default',
    'patch:2',
    'select:risk_profiles:balanced',
    'patch:6',
    'select:runtime_profiles:unbounded',
    'select:memory:markdown',
    'select:agents:personal',
    'patch:4',
    'personality:SOUL.md:personal',
    'reload',
    'health',
  ]);
  assert.deepEqual(patches[0], [
    { op: 'replace', path: 'providers.models.openai.default.model', value: 'gpt-4o' },
    { op: 'replace', path: 'providers.models.openai.default.api_key', value: 'sk-test-1234' },
  ]);
  assert.deepEqual(patches[2], [
    { op: 'replace', path: 'agents.personal.enabled', value: true },
    { op: 'replace', path: 'agents.personal.model_provider', value: 'openai.default' },
    { op: 'replace', path: 'agents.personal.risk_profile', value: 'balanced' },
    { op: 'replace', path: 'agents.personal.runtime_profile', value: 'unbounded' },
  ]);
  assert.deepEqual(personalityWrites, [
    { filename: 'SOUL.md', content: 'Be concise and helpful.', agent: 'personal' },
  ]);
}

// 7. Existing provider + existing profiles skips creating provider/profiles
async function testExistingProviderApply() {
  const calls: string[] = [];

  await applyQuickstartConfig(
    makeDraft({
      providerMode: 'existing',
      existingProvider: 'anthropic.work',
      riskMode: 'existing',
      existingRiskProfile: 'balanced',
      agentAlias: 'second',
    }),
    {
      catalog: CATALOG,
      existingRiskProfiles: ['balanced'],
      existingRuntimeProfiles: ['unbounded'],
      deps: {
        selectSectionItem: async (section, key, alias) => {
          calls.push(`select:${section}:${key}${alias ? `:${alias}` : ''}`);
          return { fields_prefix: `${section}.${key}`, created: true };
        },
        patchConfig: async (ops) => {
          calls.push(`patch:${ops.map((o) => o.path).join(',')}`);
          return { saved: true, results: [], warnings: [] };
        },
        putPersonalityFile: async () => {
          throw new Error('should not be called when system prompt is empty');
        },
        reloadDaemon: async () => {
          calls.push('reload');
          return { success: true, message: 'ok' };
        },
        waitForHealth: async () => {
          calls.push('health');
        },
      },
    },
  );

  assert.deepEqual(calls, [
    'select:memory:markdown',
    'select:agents:second',
    'patch:agents.second.enabled,agents.second.model_provider,agents.second.risk_profile,agents.second.runtime_profile',
    'reload',
    'health',
  ]);
}

await testFullApply();
await testExistingProviderApply();
console.log('quickstart.logic.test.ts: all assertions passed');

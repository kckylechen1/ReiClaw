import { getMapKeys, listProps } from './api';

export interface AgentPickerSummary {
  alias: string;
  enabled: boolean;
}

export async function loadAgentPickerSummaries(): Promise<
  AgentPickerSummary[]
> {
  const { keys } = await getMapKeys('agents');
  if (keys.length === 0) return [];

  return Promise.all(
    keys.map(async (alias): Promise<AgentPickerSummary> => {
      const { entries } = await listProps(`agents.${alias}`);
      const enabled = entries.find(
        (entry) => entry.path === `agents.${alias}.enabled`,
      );
      return {
        alias,
        enabled: enabled?.populated === true && enabled.value === 'true',
      };
    }),
  );
}

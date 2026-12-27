import type { components } from './api/schema.js';

export type AiRule = components['schemas']['AiRule'];
export type AiRuleRun = components['schemas']['AiRuleRun'];
export type AiTool = components['schemas']['AiTool'];

export type RuleTrigger = 'event' | 'schedule';
export type ToolRisk = 'read' | 'mutate' | 'destructive';
export type RuleNumberField =
  | 'debounceSeconds'
  | 'cooldownSeconds'
  | 'maxRunsPerHour'
  | 'maxTokensPerDay';

export const SCHEDULE_EVENT_KIND = 'schedule';
export const DEFAULT_PROVIDER = 'default';

export const RULE_EVENT_KINDS = [
  'movie.added',
  'movie.requested',
  'release.grabbed',
  'download.completed',
  'download.failed',
  'import.completed',
  'import.failed',
  'search.empty'
] as const;

export const CRON_PRESETS: readonly { label: string; expression: string }[] = [
  { label: 'Hourly', expression: '0 * * * *' },
  { label: 'Daily', expression: '0 0 * * *' },
  { label: 'Weekly', expression: '0 0 * * 0' }
];

export const PROMPT_PLACEHOLDERS = [
  '{{kind}}',
  '{{actor}}',
  '{{id}}',
  '{{dedupeKey}}',
  '{{createdAt}}',
  '{{payload}}',
  '{{scheduledAt}}'
] as const;

export const RULE_NUMBER_FIELDS: readonly RuleNumberField[] = [
  'debounceSeconds',
  'cooldownSeconds',
  'maxRunsPerHour',
  'maxTokensPerDay'
];

const NUMBER_LIMITS: Record<RuleNumberField, { min: number; max: number }> = {
  debounceSeconds: { min: 0, max: 86_400 },
  cooldownSeconds: { min: 0, max: 604_800 },
  maxRunsPerHour: { min: 1, max: 10_000 },
  maxTokensPerDay: { min: 0, max: 100_000_000 }
};

export const TOOL_RISKS: readonly ToolRisk[] = ['read', 'mutate', 'destructive'];

export interface RuleDraft {
  name: string;
  enabled: boolean;
  trigger: RuleTrigger;
  eventKind: string;
  schedule: string;
  filters: string;
  promptTemplate: string;
  providerId: string;
  tools: string[];
  autoApprove: string[];
  debounceSeconds: number | null;
  cooldownSeconds: number | null;
  maxRunsPerHour: number | null;
  maxTokensPerDay: number | null;
}

export function ruleTrigger(rule: AiRule | null): RuleTrigger {
  return rule?.eventKind === SCHEDULE_EVENT_KIND ? 'schedule' : 'event';
}

export function ruleDraftOf(rule: AiRule | null): RuleDraft {
  const trigger = ruleTrigger(rule);
  const filters = rule?.filters ?? {};
  return {
    name: rule?.name ?? '',
    enabled: rule?.enabled ?? true,
    trigger,
    eventKind: trigger === 'event' && rule ? rule.eventKind : 'movie.added',
    schedule: rule?.schedule ?? '',
    filters: JSON.stringify(filters, null, 2),
    promptTemplate: rule?.promptTemplate ?? '',
    providerId: rule?.providerId != null ? String(rule.providerId) : DEFAULT_PROVIDER,
    tools: rule ? [...rule.tools] : [],
    autoApprove: rule ? [...rule.autoApprove] : [],
    debounceSeconds: rule?.debounceSeconds ?? 0,
    cooldownSeconds: rule?.cooldownSeconds ?? 0,
    maxRunsPerHour: rule?.maxRunsPerHour ?? 60,
    maxTokensPerDay: rule?.maxTokensPerDay ?? 100_000
  };
}

export type ParsedFilters =
  | { ok: true; value: Record<string, never> }
  | { ok: false; message: string };

export function parseRuleFilters(text: string): ParsedFilters {
  const trimmed = text.trim();
  if (trimmed === '') return { ok: false, message: 'Enter a JSON object, or {} for no filters.' };
  let parsed: unknown;
  try {
    parsed = JSON.parse(trimmed);
  } catch {
    return { ok: false, message: 'Filters must be valid JSON.' };
  }
  if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) {
    return { ok: false, message: 'Filters must be a JSON object.' };
  }
  return { ok: true, value: parsed as Record<string, never> };
}

export function filtersProblem(draft: RuleDraft): string {
  if (draft.trigger !== 'event') return '';
  const parsed = parseRuleFilters(draft.filters);
  return parsed.ok ? '' : parsed.message;
}

export function numberFieldErrors(
  draft: RuleDraft
): Partial<Record<RuleNumberField, string>> {
  const errors: Partial<Record<RuleNumberField, string>> = {};
  for (const field of RULE_NUMBER_FIELDS) {
    const value = draft[field];
    const limits = NUMBER_LIMITS[field];
    if (typeof value !== 'number' || !Number.isFinite(value)) {
      errors[field] = 'Enter a number.';
    } else if (!Number.isInteger(value)) {
      errors[field] = 'Enter a whole number.';
    } else if (value < limits.min) {
      errors[field] = field === 'maxRunsPerHour' ? 'Must be at least 1.' : 'Must be 0 or more.';
    } else if (value > limits.max) {
      errors[field] = `Must be at most ${limits.max}.`;
    }
  }
  if (draft.trigger === 'schedule' && draft.debounceSeconds !== 0) {
    errors.debounceSeconds = 'Scheduled rules have no debounce.';
  }
  return errors;
}

export function ruleDraftProblem(draft: RuleDraft): string {
  if (draft.name.trim() === '') return 'Enter a name.';
  if (draft.promptTemplate.trim() === '') return 'Enter a prompt template.';
  if (draft.trigger === 'schedule') {
    if (draft.schedule.trim() === '') return 'Enter a cron expression.';
  } else {
    if (draft.eventKind.trim() === '') return 'Choose an event kind.';
    const filters = filtersProblem(draft);
    if (filters !== '') return filters;
  }
  const errors = numberFieldErrors(draft);
  for (const field of RULE_NUMBER_FIELDS) {
    if (errors[field]) return errors[field];
  }
  return '';
}

export function providerIdOf(value: string): number | null {
  if (value === '' || value === DEFAULT_PROVIDER) return null;
  const id = Number(value);
  return Number.isInteger(id) && id > 0 ? id : null;
}

export function autoApproveOptions(
  tools: readonly AiTool[],
  selected: readonly string[]
): AiTool[] {
  return tools.filter((tool) => tool.mayAutoApprove && selected.includes(tool.name));
}

export function allowedAutoApprove(
  draft: RuleDraft,
  tools: readonly AiTool[]
): string[] {
  if (tools.length === 0) {
    return draft.autoApprove.filter((name) => draft.tools.includes(name));
  }
  const allowed = new Set(tools.filter((tool) => tool.mayAutoApprove).map((tool) => tool.name));
  return draft.autoApprove.filter(
    (name) => draft.tools.includes(name) && allowed.has(name)
  );
}

function commonBody(draft: RuleDraft, tools: readonly AiTool[]) {
  return {
    name: draft.name.trim(),
    enabled: draft.enabled,
    eventKind: draft.trigger === 'schedule' ? SCHEDULE_EVENT_KIND : draft.eventKind,
    promptTemplate: draft.promptTemplate.trim(),
    providerId: providerIdOf(draft.providerId),
    tools: [...draft.tools],
    autoApprove: allowedAutoApprove(draft, tools),
    debounceSeconds: draft.trigger === 'schedule' ? 0 : (draft.debounceSeconds ?? 0),
    cooldownSeconds: draft.cooldownSeconds ?? 0,
    maxRunsPerHour: draft.maxRunsPerHour ?? 60,
    maxTokensPerDay: draft.maxTokensPerDay ?? 100_000
  };
}

export function ruleCreateBody(draft: RuleDraft, tools: readonly AiTool[] = []) {
  const common = commonBody(draft, tools);
  if (draft.trigger === 'schedule') {
    return {
      ...common,
      schedule: draft.schedule.trim(),
      filters: {} as Record<string, never>
    };
  }
  const parsed = parseRuleFilters(draft.filters);
  return {
    ...common,
    filters: parsed.ok ? parsed.value : ({} as Record<string, never>)
  };
}

export function ruleUpdateBody(draft: RuleDraft, tools: readonly AiTool[] = []) {
  const common = commonBody(draft, tools);
  if (draft.trigger === 'schedule') {
    return {
      ...common,
      schedule: draft.schedule.trim(),
      filters: {} as Record<string, never>
    };
  }
  const parsed = parseRuleFilters(draft.filters);
  return {
    ...common,
    schedule: null,
    filters: parsed.ok ? parsed.value : ({} as Record<string, never>)
  };
}

export function formatLocalDateTime(iso: string | null | undefined): string {
  if (!iso) return '';
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return '';
  return date.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
}

export function ruleTriggerLabel(rule: AiRule): string {
  return rule.eventKind === SCHEDULE_EVENT_KIND ? (rule.schedule ?? '') : rule.eventKind;
}

function formatLocalDateTimeWithZone(iso: string | null | undefined): string {
  if (!iso) return '';
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return '';
  return date.toLocaleString(undefined, {
    year: 'numeric',
    month: 'short',
    day: 'numeric',
    hour: 'numeric',
    minute: '2-digit',
    timeZoneName: 'short'
  });
}

export function ruleNextRunLabel(rule: AiRule): string {
  if (rule.eventKind !== SCHEDULE_EVENT_KIND || !rule.nextRunAt) return '';
  return `Next run ${formatLocalDateTimeWithZone(rule.nextRunAt)}`;
}

export function runStatusLabel(status: string): string {
  switch (status) {
    case 'pending':
      return 'Pending';
    case 'running':
      return 'Running';
    case 'ok':
      return 'Ok';
    case 'failed':
      return 'Failed';
    case 'skipped':
      return 'Skipped';
    default:
      return status;
  }
}

export function runStatusVariant(
  status: string
): 'default' | 'secondary' | 'destructive' | 'outline' {
  if (status === 'ok') return 'secondary';
  if (status === 'failed') return 'destructive';
  if (status === 'skipped') return 'outline';
  return 'default';
}

export function runTime(run: AiRuleRun): string {
  return formatLocalDateTime(run.finishedAt ?? run.startedAt ?? run.createdAt);
}

export function toolRiskLabel(risk: string): string {
  return TOOL_RISKS.find((value) => value === risk) ?? risk;
}

export function groupToolsByRisk(tools: readonly AiTool[]) {
  return TOOL_RISKS.map((risk) => ({
    risk,
    label: toolRiskLabel(risk),
    tools: tools.filter((tool) => tool.risk === risk)
  })).filter((group) => group.tools.length > 0);
}

export function canEditRule(rule: AiRule, userId: string | undefined): boolean {
  return userId !== undefined && rule.createdBy === userId;
}

export function canToggleRule(rule: AiRule, userId: string | undefined): boolean {
  return canEditRule(rule, userId) || rule.enabled;
}

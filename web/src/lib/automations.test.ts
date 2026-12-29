import { describe, expect, it } from 'vite-plus/test';
import {
	allowedAutoApprove,
	autoApproveOptions,
	canEditRule,
	canToggleRule,
	CRON_PRESETS,
	formatLocalDateTime,
	groupToolsByRisk,
	numberFieldErrors,
	parseRuleFilters,
	providerIdOf,
	ruleCreateBody,
	ruleDraftOf,
	ruleDraftProblem,
	ruleNextRunLabel,
	RULE_EVENT_KINDS,
	ruleTrigger,
	ruleTriggerLabel,
	ruleUpdateBody,
	runStatusLabel,
	runStatusVariant,
	runTime,
	SCHEDULE_EVENT_KIND,
	toolRiskLabel,
	type AiRule,
	type AiRuleRun,
	type AiTool,
	type RuleDraft
} from './automations.js';

const iso = '2026-12-20T12:00:00.000Z';

const eventRule: AiRule = {
	id: 1,
	name: 'Event rule',
	enabled: true,
	eventKind: 'movie.added',
	schedule: null,
	nextRunAt: null,
	filters: {},
	promptTemplate: 'Added {{title}}',
	providerId: 4,
	tools: ['set_monitored'],
	autoApprove: ['set_monitored'],
	debounceSeconds: 5,
	cooldownSeconds: 60,
	maxRunsPerHour: 10,
	maxTokensPerDay: 5000,
	createdBy: 'u1',
	createdAt: iso,
	updatedAt: iso
};

const scheduleRule: AiRule = {
	...eventRule,
	id: 2,
	name: 'Scheduled rule',
	eventKind: SCHEDULE_EVENT_KIND,
	schedule: '0 3 * * *',
	nextRunAt: '2026-12-21T03:00:00.000Z',
	filters: {},
	tools: [],
	autoApprove: [],
	debounceSeconds: 0
};

const tools: AiTool[] = [
	{
		name: 'list_movies',
		description: 'List movies.',
		permission: 'library:read',
		risk: 'read',
		requiresApproval: false,
		mayAutoApprove: false
	},
	{
		name: 'set_monitored',
		description: 'Change monitoring.',
		permission: 'library:edit',
		risk: 'mutate',
		requiresApproval: true,
		mayAutoApprove: true
	},
	{
		name: 'delete_movie',
		description: 'Delete a movie.',
		permission: 'library:delete',
		risk: 'destructive',
		requiresApproval: true,
		mayAutoApprove: false
	}
];

const draft = (overrides: Partial<RuleDraft> = {}): RuleDraft => ({
	...ruleDraftOf(null),
	name: 'Rule',
	promptTemplate: 'Run',
	...overrides
});

describe('rule drafts', () => {
	it('lists the persisted event kinds for event rules', () => {
		expect(RULE_EVENT_KINDS).toEqual([
			'movie.added',
			'movie.requested',
			'release.grabbed',
			'download.completed',
			'download.failed',
			'import.completed',
			'import.failed',
			'search.empty',
			'show.added',
			'show.requested',
			'request.approved',
			'request.denied',
			'subtitle.downloaded',
			'task.failed'
		]);
	});

	it('copies an event or scheduled rule into a draft', () => {
		const event = ruleDraftOf(eventRule);
		expect(event.trigger).toBe('event');
		expect(event.eventKind).toBe('movie.added');
		expect(event.providerId).toBe('4');
		expect(event.filters).toBe('{}');
		expect(event.tools).toEqual(['set_monitored']);
		expect(event.autoApprove).toEqual(['set_monitored']);

		const scheduled = ruleDraftOf(scheduleRule);
		expect(scheduled.trigger).toBe('schedule');
		expect(scheduled.eventKind).toBe('movie.added');
		expect(scheduled.schedule).toBe('0 3 * * *');
		expect(scheduled.debounceSeconds).toBe(0);
		expect(ruleDraftOf(null).enabled).toBe(true);
		expect(ruleTrigger(eventRule)).toBe('event');
		expect(ruleTrigger(scheduleRule)).toBe('schedule');
		expect(ruleTrigger(null)).toBe('event');
	});

	it('parses filters as a JSON object', () => {
		expect(parseRuleFilters(' { "movieId": 7 } ')).toEqual({
			ok: true,
			value: { movieId: 7 }
		});
		expect(parseRuleFilters('').ok).toBe(false);
		expect(parseRuleFilters('{')).toEqual({
			ok: false,
			message: 'Filters must be valid JSON.'
		});
		expect(parseRuleFilters('[]')).toEqual({
			ok: false,
			message: 'Filters must be a JSON object.'
		});
		expect(parseRuleFilters('null').ok).toBe(false);
	});

	it('validates required fields, filters and numbers', () => {
		expect(ruleDraftProblem(draft({ name: ' ' }))).toBe('Enter a name.');
		expect(ruleDraftProblem(draft({ promptTemplate: '' }))).toBe('Enter a prompt template.');
		expect(ruleDraftProblem(draft({ eventKind: '' }))).toBe('Choose an event kind.');
		expect(ruleDraftProblem(draft({ filters: '[' }))).toBe('Filters must be valid JSON.');
		expect(ruleDraftProblem(draft({ trigger: 'schedule', schedule: ' ' }))).toBe(
			'Enter a cron expression.'
		);
		expect(ruleDraftProblem(draft({ trigger: 'schedule', schedule: '* * * * *' }))).toBe('');
		expect(
			ruleDraftProblem(draft({ trigger: 'schedule', schedule: '* * * * *', debounceSeconds: 5 }))
		).toBe('Scheduled rules have no debounce.');
		expect(ruleDraftProblem(draft({ maxRunsPerHour: null }))).toBe('Enter a number.');
		expect(ruleDraftProblem(draft({ cooldownSeconds: -1 }))).toBe('Must be 0 or more.');
		expect(ruleDraftProblem(draft({ maxRunsPerHour: 0 }))).toBe('Must be at least 1.');
		expect(numberFieldErrors(draft({ maxTokensPerDay: null }))).toEqual({
			maxTokensPerDay: 'Enter a number.'
		});
	});

	it('rejects fractional numbers and values above the server limits', () => {
		expect(numberFieldErrors(draft({ debounceSeconds: 1.5 }))).toEqual({
			debounceSeconds: 'Enter a whole number.'
		});
		expect(numberFieldErrors(draft({ debounceSeconds: 86_401 }))).toEqual({
			debounceSeconds: 'Must be at most 86400.'
		});
		expect(numberFieldErrors(draft({ cooldownSeconds: 604_801 }))).toEqual({
			cooldownSeconds: 'Must be at most 604800.'
		});
		expect(numberFieldErrors(draft({ maxRunsPerHour: 10_001 }))).toEqual({
			maxRunsPerHour: 'Must be at most 10000.'
		});
		expect(numberFieldErrors(draft({ maxTokensPerDay: 100_000_001 }))).toEqual({
			maxTokensPerDay: 'Must be at most 100000000.'
		});
		expect(
			numberFieldErrors(
				draft({
					debounceSeconds: 86_400,
					cooldownSeconds: 604_800,
					maxRunsPerHour: 10_000,
					maxTokensPerDay: 100_000_000
				})
			)
		).toEqual({});
	});

	it('builds create and update bodies for both trigger types', () => {
		const eventDraft = draft({
			filters: '{"movieId": 7}',
			providerId: '4',
			tools: ['set_monitored', 'delete_movie'],
			autoApprove: ['set_monitored', 'delete_movie'],
			debounceSeconds: 5
		});
		expect(ruleCreateBody(eventDraft, tools)).toEqual({
			name: 'Rule',
			enabled: true,
			eventKind: 'movie.added',
			filters: { movieId: 7 },
			promptTemplate: 'Run',
			providerId: 4,
			tools: ['set_monitored', 'delete_movie'],
			autoApprove: ['set_monitored'],
			debounceSeconds: 5,
			cooldownSeconds: 0,
			maxRunsPerHour: 60,
			maxTokensPerDay: 100_000
		});

		const scheduledDraft = draft({
			trigger: 'schedule',
			schedule: ' 0 0 * * * ',
			debounceSeconds: 10
		});
		expect(ruleCreateBody(scheduledDraft, tools)).toEqual({
			name: 'Rule',
			enabled: true,
			eventKind: 'schedule',
			schedule: '0 0 * * *',
			filters: {},
			promptTemplate: 'Run',
			providerId: null,
			tools: [],
			autoApprove: [],
			debounceSeconds: 0,
			cooldownSeconds: 0,
			maxRunsPerHour: 60,
			maxTokensPerDay: 100_000
		});

		expect(ruleUpdateBody(eventDraft, tools)).toMatchObject({
			eventKind: 'movie.added',
			schedule: null,
			filters: { movieId: 7 }
		});
		expect(ruleUpdateBody(scheduledDraft, tools)).toMatchObject({
			eventKind: 'schedule',
			schedule: '0 0 * * *',
			filters: {}
		});
		expect(ruleCreateBody(draft({ filters: '[]' }), tools).filters).toEqual({});
	});

	it('limits autoApprove to selected tools that may auto-approve', () => {
		expect(providerIdOf('default')).toBeNull();
		expect(providerIdOf('')).toBeNull();
		expect(providerIdOf('4')).toBe(4);
		expect(providerIdOf('nope')).toBeNull();
		expect(autoApproveOptions(tools, ['set_monitored', 'delete_movie']).map((t) => t.name)).toEqual(
			['set_monitored']
		);
		expect(
			allowedAutoApprove(
				draft({
					tools: ['set_monitored', 'delete_movie'],
					autoApprove: ['set_monitored', 'delete_movie', 'not_tool']
				}),
				tools
			)
		).toEqual(['set_monitored']);
		expect(
			allowedAutoApprove(draft({ tools: ['set_monitored'], autoApprove: ['set_monitored'] }), [])
		).toEqual(['set_monitored']);
	});

	it('formats triggers, next runs, times and statuses', () => {
		expect(ruleTriggerLabel(eventRule)).toBe('movie.added');
		expect(ruleTriggerLabel(scheduleRule)).toBe('0 3 * * *');
		expect(ruleNextRunLabel(eventRule)).toBe('');
		expect(ruleNextRunLabel({ ...scheduleRule, enabled: false, nextRunAt: null })).toBe('');
		expect(ruleNextRunLabel(scheduleRule)).toContain('Next run');
		const zone = new Intl.DateTimeFormat(undefined, { timeZoneName: 'short' })
			.formatToParts(new Date(scheduleRule.nextRunAt!))
			.find((part) => part.type === 'timeZoneName')?.value;
		expect(zone).toBeTruthy();
		expect(ruleNextRunLabel(scheduleRule)).toContain(zone!);
		expect(formatLocalDateTime(scheduleRule.nextRunAt)).not.toBe('');
		expect(formatLocalDateTime(null)).toBe('');
		expect(formatLocalDateTime('not a date')).toBe('');
		expect(CRON_PRESETS.map((preset) => preset.label)).toEqual(['Hourly', 'Daily', 'Weekly']);
		expect(runStatusLabel('ok')).toBe('Ok');
		expect(runStatusLabel('failed')).toBe('Failed');
		expect(runStatusLabel('skipped')).toBe('Skipped');
		expect(runStatusLabel('pending')).toBe('Pending');
		expect(runStatusLabel('running')).toBe('Running');
		expect(runStatusLabel('other')).toBe('other');
		expect(runStatusVariant('ok')).toBe('secondary');
		expect(runStatusVariant('failed')).toBe('destructive');
		expect(runStatusVariant('skipped')).toBe('outline');
		expect(runStatusVariant('pending')).toBe('default');
		const run: AiRuleRun = {
			id: 1,
			ruleId: 1,
			eventId: null,
			threadId: null,
			dedupeKey: 'manual:1',
			status: 'ok',
			dueAt: iso,
			startedAt: null,
			finishedAt: null,
			output: 'Done',
			error: null,
			reason: null,
			createdAt: iso
		};
		expect(runTime(run)).not.toBe('');
	});

	it('groups tools by risk and checks rule ownership', () => {
		expect(toolRiskLabel('mutate')).toBe('mutate');
		expect(toolRiskLabel('other')).toBe('other');
		const groups = groupToolsByRisk(tools);
		expect(groups.map((group) => group.risk)).toEqual(['read', 'mutate', 'destructive']);
		expect(groups[1].tools.map((tool) => tool.name)).toEqual(['set_monitored']);
		expect(canEditRule(eventRule, 'u1')).toBe(true);
		expect(canEditRule(eventRule, 'u2')).toBe(false);
		expect(canEditRule(eventRule, undefined)).toBe(false);
		expect(canToggleRule(eventRule, 'u1')).toBe(true);
		expect(canToggleRule(eventRule, 'u2')).toBe(true);
		expect(canToggleRule({ ...eventRule, enabled: false }, 'u1')).toBe(true);
		expect(canToggleRule({ ...eventRule, enabled: false }, 'u2')).toBe(false);
	});
});

// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import AutomationFormDialog from '#lib/components/automation-form-dialog.svelte';
import type { AiRule, AiTool } from '#lib/automations.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), PATCH: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);
const patch = vi.mocked(api.PATCH);

const iso = '2026-12-20T12:00:00.000Z';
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

const scheduleRule: AiRule = {
	id: 2,
	name: 'Nightly',
	enabled: true,
	eventKind: 'schedule',
	schedule: '0 3 * * *',
	nextRunAt: '2026-12-21T03:00:00.000Z',
	filters: {},
	promptTemplate: 'Run at {{scheduledAt}}',
	providerId: null,
	tools: [],
	autoApprove: [],
	debounceSeconds: 0,
	cooldownSeconds: 0,
	maxRunsPerHour: 60,
	maxTokensPerDay: 100_000,
	createdBy: 'u1',
	createdAt: iso,
	updatedAt: iso
};

afterEach(cleanup);
beforeEach(async () => {
	await setup();
	vi.clearAllMocks();
	get.mockImplementation((async (path: string) => {
		if (path === '/api/v1/ai/providers') {
			return {
				data: [
					{
						id: 4,
						name: 'Local',
						kind: 'openai_compatible',
						url: 'http://ai.test/v1',
						model: 'gpt-test',
						hasApiKey: false,
						apiKeyMustBeReentered: false,
						enabled: true,
						createdAt: iso
					}
				],
				error: undefined
			};
		}
		if (path === '/api/v1/ai/tools') {
			return { data: tools, error: undefined };
		}
		throw new Error(`Unexpected GET ${path}`);
	}) as never);
});

async function renderDialog(rule: AiRule | null, readOnly = false) {
	const result = render(
		AutomationFormDialog,
		{ props: { open: true, rule, readOnly } },
		{ wrapper: QueryWrapper }
	);
	await screen.findByLabelText('Name');
	return result;
}

function formOf() {
	const form = document.querySelector('form');
	if (!form) throw new Error('The automation form did not render.');
	return form;
}

async function chooseSelect(id: string, label: string) {
	const trigger = document.getElementById(id);
	if (!trigger) throw new Error(`Missing select ${id}`);
	await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
	const option = await screen.findByRole('option', { name: label });
	await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
	await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
}

describe('automation form dialog', () => {
	it('creates an event rule with selected tools and auto-approval', async () => {
		post.mockResolvedValue({ data: scheduleRule, error: undefined } as never);
		await renderDialog(null);
		await screen.findByRole('checkbox', { name: 'set_monitored' });
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: ' Added ' } });
		await fireEvent.input(screen.getByLabelText('Prompt template'), {
			target: { value: ' Movie {{title}} added ' }
		});
		await fireEvent.click(screen.getByRole('checkbox', { name: 'set_monitored' }));
		await fireEvent.click(screen.getByRole('checkbox', { name: 'Auto-approve set_monitored' }));
		await fireEvent.submit(formOf());

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/ai/rules', {
				body: {
					name: 'Added',
					enabled: true,
					eventKind: 'movie.added',
					filters: {},
					promptTemplate: 'Movie {{title}} added',
					providerId: null,
					tools: ['set_monitored'],
					autoApprove: ['set_monitored'],
					debounceSeconds: 0,
					cooldownSeconds: 0,
					maxRunsPerHour: 60,
					maxTokensPerDay: 100_000
				}
			})
		);
	});

	it('creates a scheduled rule from a cron preset', async () => {
		post.mockResolvedValue({ data: scheduleRule, error: undefined } as never);
		await renderDialog(null);
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Nightly' } });
		await chooseSelect('automation-trigger', 'Schedule');
		await fireEvent.click(await screen.findByRole('button', { name: 'Daily' }));
		await fireEvent.input(screen.getByLabelText('Prompt template'), {
			target: { value: 'Run at {{scheduledAt}}' }
		});
		expect((screen.getByLabelText('Cron expression') as HTMLInputElement).value).toBe('0 0 * * *');
		expect(screen.queryByLabelText('Debounce (seconds)')).toBeNull();
		expect(screen.queryByLabelText('Filters (JSON)')).toBeNull();
		await fireEvent.submit(formOf());

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/ai/rules', {
				body: {
					name: 'Nightly',
					enabled: true,
					eventKind: 'schedule',
					schedule: '0 0 * * *',
					filters: {},
					promptTemplate: 'Run at {{scheduledAt}}',
					providerId: null,
					tools: [],
					autoApprove: [],
					debounceSeconds: 0,
					cooldownSeconds: 0,
					maxRunsPerHour: 60,
					maxTokensPerDay: 100_000
				}
			})
		);
	});

	it('shows API field errors on the matching control', async () => {
		patch.mockResolvedValue({
			data: undefined,
			error: {
				status: 422,
				title: 'Validation failed',
				code: 'validation',
				errors: [{ field: 'schedule', message: 'must have 5 fields' }]
			}
		} as never);
		await renderDialog(scheduleRule);
		await fireEvent.submit(formOf());

		expect(await screen.findByText('must have 5 fields')).toBeTruthy();
		expect(patch).toHaveBeenCalledWith('/api/v1/ai/rules/{id}', {
			params: { path: { id: 2 } },
			body: {
				name: 'Nightly',
				enabled: true,
				eventKind: 'schedule',
				schedule: '0 3 * * *',
				filters: {},
				promptTemplate: 'Run at {{scheduledAt}}',
				providerId: null,
				tools: [],
				autoApprove: [],
				debounceSeconds: 0,
				cooldownSeconds: 0,
				maxRunsPerHour: 60,
				maxTokensPerDay: 100_000
			}
		});
	});

	it('offers auto-approval only for selected tools that allow it', async () => {
		await renderDialog(null);
		const tool = await screen.findByRole('checkbox', { name: 'set_monitored' });
		const read = screen.getByRole('checkbox', { name: 'list_movies' });
		const destructive = screen.getByRole('checkbox', { name: 'delete_movie' });
		await fireEvent.click(tool);
		await fireEvent.click(read);
		await fireEvent.click(destructive);

		expect(screen.getByRole('checkbox', { name: 'Auto-approve set_monitored' })).toBeTruthy();
		expect(screen.queryByRole('checkbox', { name: 'Auto-approve list_movies' })).toBeNull();
		expect(screen.queryByRole('checkbox', { name: 'Auto-approve delete_movie' })).toBeNull();

		await fireEvent.click(screen.getByRole('checkbox', { name: 'Auto-approve set_monitored' }));
		await fireEvent.click(tool);
		expect(screen.queryByRole('checkbox', { name: 'Auto-approve set_monitored' })).toBeNull();
	});

	it('renders a read-only view without a save action', async () => {
		await renderDialog(scheduleRule, true);
		expect((screen.getByLabelText('Name') as HTMLInputElement).disabled).toBe(true);
		expect((screen.getByLabelText('Cron expression') as HTMLInputElement).disabled).toBe(true);
		expect(screen.queryByRole('button', { name: 'Save' })).toBeNull();
		expect(screen.getAllByRole('button', { name: 'Close' }).length).toBeGreaterThan(0);
	});
});

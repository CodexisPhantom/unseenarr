// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import TasksSection from '#lib/components/tasks-section.svelte';
import type { TaskSettings } from '#lib/settings-forms.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), PUT: vi.fn() }
}));

const get = vi.mocked(api.GET);
const put = vi.mocked(api.PUT);

const settings: TaskSettings = {
	paused: false,
	rssSyncIntervalMinutes: 30,
	missingSearchIntervalHours: 24,
	metadataRefreshIntervalHours: 24,
	subtitleSearchIntervalHours: 24,
	diskScanIntervalHours: 24,
	requestsExpireIntervalHours: 24,
	trashSyncIntervalHours: 24,
	overridden: []
};

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});
beforeEach(async () => {
	await setup();
	session.me = {
		user: {
			id: 'u1',
			name: 'Owner',
			email: 'owner@example.com',
			twoFactorEnabled: false,
			twoFactorRequired: false
		},
		roles: [],
		isOwner: true,
		permissions: ['settings:read', 'settings:manage'],
		scopedPermissions: []
	};
});

async function renderWith(current: TaskSettings) {
	get.mockResolvedValue({ data: current, error: undefined } as never);
	put.mockResolvedValue({ data: current, error: undefined } as never);
	render(TasksSection, {}, { wrapper: QueryWrapper });
	await screen.findByLabelText('Pause automatic searches and RSS');
}

describe('TasksSection', () => {
	it('sends only the changed fields', async () => {
		await renderWith(settings);
		await fireEvent.click(screen.getByRole('switch'));
		await fireEvent.input(screen.getByLabelText('RSS sync interval, in minutes'), {
			target: { value: '15' }
		});
		const form = screen.getByRole('button', { name: 'Save' }).closest('form');
		if (!form) throw new Error('The automation form did not render.');
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/settings/tasks', {
				body: { paused: true, rssSyncIntervalMinutes: 15 }
			})
		);
	});

	it('disables overridden fields and saves the others', async () => {
		await renderWith({
			...settings,
			overridden: ['paused', 'rssSyncIntervalMinutes']
		});
		expect((screen.getByRole('switch') as HTMLButtonElement).disabled).toBe(true);
		expect(
			(screen.getByLabelText('RSS sync interval, in minutes') as HTMLInputElement).disabled
		).toBe(true);
		expect(screen.getAllByText('Set by an environment variable').length).toBe(2);

		await fireEvent.input(screen.getByLabelText('Disk scan interval, in hours'), {
			target: { value: '6' }
		});
		const form = screen.getByRole('button', { name: 'Save' }).closest('form');
		if (!form) throw new Error('The automation form did not render.');
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/settings/tasks', {
				body: { diskScanIntervalHours: 6 }
			})
		);
	});
});

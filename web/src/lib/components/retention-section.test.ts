// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import RetentionSection from '#lib/components/retention-section.svelte';
import type { RetentionSettings } from '#lib/settings-forms.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), PUT: vi.fn() }
}));

const get = vi.mocked(api.GET);
const put = vi.mocked(api.PUT);

const settings: RetentionSettings = {
	auditLogRetentionDays: 0,
	historyRetentionDays: 0,
	indexerHistoryRetentionDays: 0,
	chatRetentionDays: 90,
	eventsRetentionDays: 0,
	ruleRunRetentionDays: 0,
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

async function renderWith(current: RetentionSettings = settings) {
	get.mockResolvedValue({ data: current, error: undefined } as never);
	put.mockResolvedValue({ data: current, error: undefined } as never);
	const result = render(RetentionSection, {}, { wrapper: QueryWrapper });
	await screen.findByLabelText('AI chats kept for, in days');
	return result;
}

function formOf() {
	const form = screen.getByRole('button', { name: 'Save' }).closest('form');
	if (!form) throw new Error('The retention form did not render.');
	return form;
}

describe('RetentionSection', () => {
	it('uses field groups and renders the corrected retention copy', async () => {
		const { container } = await renderWith();
		expect(container.querySelectorAll('[data-slot="field-group"]').length).toBe(1);
		expect(container.querySelectorAll('[data-slot="field"]').length).toBe(6);
		expect(
			screen.getByText(
				/How long audit log rows, history rows, indexer history rows, AI chats, events and AI rule runs are kept/
			)
		).toBeTruthy();
		expect(
			screen.getByText(/Pending and running AI rule runs are never deleted/)
		).toBeTruthy();
	});

	it('sends only the changed fields', async () => {
		await renderWith();
		await fireEvent.input(screen.getByLabelText('AI chats kept for, in days'), {
			target: { value: '30' }
		});
		await fireEvent.input(screen.getByLabelText('Events kept for, in days'), {
			target: { value: '14' }
		});
		await fireEvent.input(screen.getByLabelText('Indexer history rows kept for, in days'), {
			target: { value: '21' }
		});
		await fireEvent.input(screen.getByLabelText('AI rule runs kept for, in days'), {
			target: { value: '45' }
		});
		await fireEvent.submit(formOf());

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/settings/retention', {
				body: {
					chatRetentionDays: 30,
					eventsRetentionDays: 14,
					indexerHistoryRetentionDays: 21,
					ruleRunRetentionDays: 45
				}
			})
		);
	});

	it('keeps unsaved edits when the query refetches', async () => {
		await renderWith();
		const input = screen.getByLabelText('Audit log rows kept for, in days') as HTMLInputElement;
		await fireEvent.input(input, { target: { value: '15' } });

		get.mockResolvedValue({
			data: { ...settings, auditLogRetentionDays: 30 },
			error: undefined
		} as never);
		window.dispatchEvent(new Event('visibilitychange'));
		await vi.waitFor(() => expect(get).toHaveBeenCalledTimes(2));
		await new Promise((resolve) => setTimeout(resolve, 50));
		expect(input.value).toBe('15');
	});

	it('adopts new settings when the draft is unchanged', async () => {
		await renderWith();
		const input = screen.getByLabelText('AI chats kept for, in days') as HTMLInputElement;

		get.mockResolvedValue({
			data: { ...settings, chatRetentionDays: 14 },
			error: undefined
		} as never);
		window.dispatchEvent(new Event('visibilitychange'));
		await vi.waitFor(() => expect(input.value).toBe('14'));
	});
});

// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import NotificationFormDialog from '#lib/components/notification-form-dialog.svelte';
import type { NotificationEvent, NotificationTarget } from '#lib/notifications.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { POST: vi.fn(), PATCH: vi.fn() }
}));

const patch = vi.mocked(api.PATCH);

afterEach(cleanup);
beforeEach(async () => {
	await setup();
	vi.clearAllMocks();
});

const allEvents: NotificationEvent[] = [
	'grabbed',
	'imported',
	'failed',
	'request_created',
	'request_approved',
	'request_denied',
	'request_fulfilled'
];

const target: NotificationTarget = {
	id: 3,
	name: 'Ops',
	kind: 'webhook',
	hasUrl: true,
	urlMustBeReentered: false,
	events: allEvents,
	enabled: true,
	createdAt: '2026-01-01T00:00:00Z'
};

async function renderDialog(value: NotificationTarget | null) {
	render(NotificationFormDialog, { props: { open: true, target: value } }, { wrapper: QueryWrapper });
	await screen.findByLabelText('Name');
	const form = document.querySelector('form');
	if (!form) throw new Error('The notification form did not render.');
	return form;
}

describe('notification-form-dialog', () => {
	it('keeps every event when saving a target without changing them', async () => {
		patch.mockResolvedValue({ data: target } as never);
		const form = await renderDialog(target);
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/settings/notifications/{id}', {
				params: { path: { id: 3 } },
				body: {
					name: 'Ops',
					url: undefined,
					events: allEvents,
					enabled: true
				}
			})
		);
	});

	it('selects a request event and keeps the existing ones', async () => {
		patch.mockResolvedValue({ data: target } as never);
		const form = await renderDialog({ ...target, events: ['grabbed'] });
		const created = screen.getByRole('checkbox', { name: /Request created/ });
		expect(created.getAttribute('aria-checked')).toBe('false');

		await fireEvent.click(created);
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/settings/notifications/{id}', {
				params: { path: { id: 3 } },
				body: {
					name: 'Ops',
					url: undefined,
					events: ['grabbed', 'request_created'],
					enabled: true
				}
			})
		);
	});

	it('offers request events for webhook and discord targets', async () => {
		await renderDialog({ ...target, kind: 'discord' });
		expect(screen.getAllByRole('checkbox')).toHaveLength(allEvents.length);
		for (const label of [
			'Request created',
			'Request approved',
			'Request denied',
			'Request fulfilled'
		]) {
			expect(screen.getByRole('checkbox', { name: new RegExp(label) })).toBeTruthy();
		}
	});

	it('offers only grabbed and imported for arr-format targets', async () => {
		await renderDialog({ ...target, kind: 'radarr_webhook', events: ['grabbed', 'imported'] });
		expect(screen.getAllByRole('checkbox')).toHaveLength(2);
		expect(screen.getByRole('checkbox', { name: /Grabbed/ })).toBeTruthy();
		expect(screen.getByRole('checkbox', { name: /Imported/ })).toBeTruthy();
		expect(screen.queryByRole('checkbox', { name: /Request created/ })).toBeNull();
		expect(screen.queryByRole('checkbox', { name: /Failed/ })).toBeNull();
	});
});

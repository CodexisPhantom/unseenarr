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
const post = vi.mocked(api.POST);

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
	'request_fulfilled',
	'seeding_stopped',
	'seeding_disappeared'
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

function checkbox(name: RegExp) {
	return screen.getByRole('checkbox', { name });
}

async function chooseKind(label: string) {
	const trigger = screen.getByRole('combobox');
	await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
	const option = await screen.findByRole('option', { name: label });
	await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
	await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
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
		const created = checkbox(/Request created/);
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

	it('offers all events for a webhook target', async () => {
		await renderDialog({ ...target, kind: 'webhook' });
		expect(screen.getAllByRole('checkbox')).toHaveLength(allEvents.length);
		for (const label of [
			'Grabbed',
			'Imported',
			'Failed',
			'Request created',
			'Request approved',
			'Request denied',
			'Request fulfilled',
			'Seeding stopped',
			'Seeding disappeared'
		]) {
			expect(checkbox(new RegExp(label))).toBeTruthy();
		}
	});

	it('offers all events for a discord target', async () => {
		await renderDialog({ ...target, kind: 'discord' });
		expect(screen.getAllByRole('checkbox')).toHaveLength(allEvents.length);
		expect(checkbox(/Request created/)).toBeTruthy();
		expect(checkbox(/Request approved/)).toBeTruthy();
		expect(checkbox(/Request denied/)).toBeTruthy();
		expect(checkbox(/Request fulfilled/)).toBeTruthy();
	});

	for (const kind of ['radarr_webhook', 'sonarr_webhook'] as const) {
		it(`offers only grabbed and imported for ${kind} targets`, async () => {
			await renderDialog({ ...target, kind, events: ['grabbed', 'imported'] });
			expect(screen.getAllByRole('checkbox')).toHaveLength(2);
			expect(checkbox(/Grabbed/)).toBeTruthy();
			expect(checkbox(/Imported/)).toBeTruthy();
			expect(screen.queryByRole('checkbox', { name: /Request created/ })).toBeNull();
			expect(screen.queryByRole('checkbox', { name: /Failed/ })).toBeNull();
		});
	}

	it('shows stored unsupported events on an arr target so they can be unchecked', async () => {
		patch.mockResolvedValue({ data: target } as never);
		const form = await renderDialog({
			...target,
			kind: 'radarr_webhook',
			events: ['grabbed', 'failed', 'request_created']
		});
		expect(screen.getAllByRole('checkbox')).toHaveLength(4);
		const failed = checkbox(/Failed/);
		const created = checkbox(/Request created/);
		expect(failed.getAttribute('aria-checked')).toBe('true');
		expect(created.getAttribute('aria-checked')).toBe('true');
		expect(screen.getByRole('alert').textContent).toBe(
			'Webhook (Radarr format) targets cannot receive Failed and Request created events. Uncheck Failed and Request created.'
		);
		expect(screen.getByRole('button', { name: 'Save' }).hasAttribute('disabled')).toBe(true);

		await fireEvent.click(failed);
		await fireEvent.click(created);
		expect(screen.queryByRole('checkbox', { name: /Failed/ })).toBeNull();
		expect(screen.queryByRole('alert')).toBeNull();
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/settings/notifications/{id}', {
				params: { path: { id: 3 } },
				body: {
					name: 'Ops',
					url: undefined,
					events: ['grabbed'],
					enabled: true
				}
			})
		);
	});

	it('shows a stored event it does not recognize and keeps it on save', async () => {
		patch.mockResolvedValue({ data: target } as never);
		const events = ['failed', 'future_event'] as unknown as NotificationEvent[];
		const form = await renderDialog({ ...target, kind: 'discord', events });
		expect(checkbox(/future_event/).getAttribute('aria-checked')).toBe('true');
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/settings/notifications/{id}', {
				params: { path: { id: 3 } },
				body: {
					name: 'Ops',
					url: undefined,
					events: ['failed', 'future_event'],
					enabled: true
				}
			})
		);
	});

	it('starts a new target with default events and submits kind and URL', async () => {
		post.mockResolvedValue({ data: { ...target, id: 4 } } as never);
		const form = await renderDialog(null);
		expect(screen.getAllByRole('checkbox')).toHaveLength(allEvents.length);
		expect(checkbox(/Grabbed/).getAttribute('aria-checked')).toBe('true');
		expect(checkbox(/Imported/).getAttribute('aria-checked')).toBe('true');
		expect(checkbox(/Failed/).getAttribute('aria-checked')).toBe('true');
		expect(checkbox(/Request created/).getAttribute('aria-checked')).toBe('false');

		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: ' Alerts ' } });
		await fireEvent.input(screen.getByLabelText('URL'), {
			target: { value: ' https://hooks.test/x ' }
		});
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/settings/notifications', {
				body: {
					name: 'Alerts',
					url: 'https://hooks.test/x',
					events: ['grabbed', 'imported', 'failed'],
					enabled: true,
					kind: 'webhook'
				}
			})
		);
	});

	for (const [kind, label] of [
		['radarr_webhook', 'Webhook (Radarr format)'],
		['sonarr_webhook', 'Webhook (Sonarr format)']
	] as const) {
		it(`saves a new target switched to ${label} with only supported events`, async () => {
			post.mockResolvedValue({ data: { ...target, id: 4 } } as never);
			const form = await renderDialog(null);
			await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Alerts' } });
			await fireEvent.input(screen.getByLabelText('URL'), {
				target: { value: 'https://hooks.test/x' }
			});
			await chooseKind(label);

			expect(screen.getByRole('combobox').textContent).toContain(label);
			expect(screen.getAllByRole('checkbox')).toHaveLength(2);
			expect(checkbox(/Grabbed/).getAttribute('aria-checked')).toBe('true');
			expect(checkbox(/Imported/).getAttribute('aria-checked')).toBe('true');
			expect(screen.queryByRole('checkbox', { name: /Failed/ })).toBeNull();
			expect(screen.queryByRole('alert')).toBeNull();
			await fireEvent.submit(form);

			await vi.waitFor(() =>
				expect(post).toHaveBeenCalledWith('/api/v1/settings/notifications', {
					body: {
						name: 'Alerts',
						url: 'https://hooks.test/x',
						events: ['grabbed', 'imported'],
						enabled: true,
						kind
					}
				})
			);
		});
	}

	it('keeps selected events when switching to an arr kind and back', async () => {
		await renderDialog(null);
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Alerts' } });
		await fireEvent.input(screen.getByLabelText('URL'), {
			target: { value: 'https://hooks.test/x' }
		});
		await fireEvent.click(checkbox(/Request created/));
		expect(checkbox(/Request created/).getAttribute('aria-checked')).toBe('true');

		await chooseKind('Webhook (Radarr format)');
		expect(screen.getByRole('combobox').textContent).toContain('Webhook (Radarr format)');
		expect(screen.getAllByRole('checkbox')).toHaveLength(2);
		expect(checkbox(/Grabbed/).getAttribute('aria-checked')).toBe('true');
		expect(checkbox(/Imported/).getAttribute('aria-checked')).toBe('true');
		expect(screen.queryByRole('checkbox', { name: /Failed/ })).toBeNull();
		expect(screen.queryByRole('checkbox', { name: /Request created/ })).toBeNull();
		expect(screen.queryByRole('alert')).toBeNull();

		await chooseKind('Webhook');
		expect(screen.getByRole('combobox').textContent).toContain('Webhook');
		expect(screen.getAllByRole('checkbox')).toHaveLength(allEvents.length);
		expect(checkbox(/Failed/).getAttribute('aria-checked')).toBe('true');
		expect(checkbox(/Request created/).getAttribute('aria-checked')).toBe('true');
		expect(screen.queryByRole('alert')).toBeNull();
	});

	it('requires an event that would be sent when only hidden selections remain', async () => {
		await renderDialog(null);
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Alerts' } });
		await fireEvent.input(screen.getByLabelText('URL'), {
			target: { value: 'https://hooks.test/x' }
		});
		await fireEvent.click(checkbox(/Grabbed/));
		await fireEvent.click(checkbox(/Imported/));

		await chooseKind('Webhook (Radarr format)');
		expect(screen.getAllByRole('checkbox')).toHaveLength(2);
		expect(checkbox(/Grabbed/).getAttribute('aria-checked')).toBe('false');
		expect(checkbox(/Imported/).getAttribute('aria-checked')).toBe('false');
		expect(screen.getByRole('alert').textContent).toBe('Select at least one event.');
		expect(screen.getByRole('button', { name: 'Save' }).hasAttribute('disabled')).toBe(true);
	});
});

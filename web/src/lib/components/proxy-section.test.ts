// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import ProxySection from '#lib/components/proxy-section.svelte';
import type { Proxy } from '#lib/proxy.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);
const del = vi.mocked(api.DELETE);

const work: Proxy = {
	id: 1,
	name: 'Work',
  address: 'socks5h://proxy.example:1080',
  hasCredentials: true,
  urlMustBeReentered: false,
  urlInvalid: false,
  bypassLocal: true,
  indexerCount: 1,
  overridden: []
};

const home: Proxy = {
	id: 2,
	name: 'Home',
  address: 'http://proxy.home:3128',
  hasCredentials: false,
  urlMustBeReentered: false,
  urlInvalid: false,
  bypassLocal: false,
  indexerCount: 0,
  overridden: []
};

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
		permissions: ['settings:manage'],
		scopedPermissions: []
	};
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('proxy-section', () => {
	it('shows a message when the test request fails', async () => {
		get.mockResolvedValue({ data: [work], error: undefined } as never);
		post.mockRejectedValue(new Error('Network unavailable'));
		render(ProxySection, {}, { wrapper: QueryWrapper });
		await screen.findByText('Work');

		await fireEvent.click(screen.getByRole('button', { name: 'Test' }));

		expect(await screen.findByText('Network unavailable')).toBeTruthy();
		expect(screen.getByRole('status').textContent).toContain('Network unavailable');
	});

	it('asks where the indexers of a used proxy should go before removing it', async () => {
		get.mockResolvedValue({ data: [work, home], error: undefined } as never);
		del.mockResolvedValue({ data: undefined, error: undefined } as never);
		render(ProxySection, {}, { wrapper: QueryWrapper });
		const row = (await screen.findByText('Work')).closest('tr');
		if (!row) throw new Error('The proxy row did not render.');

		await fireEvent.click(within(row).getByRole('button', { name: 'Remove' }));
		const dialog = await screen.findByRole('alertdialog');
		expect(within(dialog).getByText(/1 indexer uses this proxy/)).toBeTruthy();
		const trigger = within(dialog).getByRole('combobox');
		await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
		const option = await screen.findByRole('option', { name: 'Home' });
		await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Remove' }));

		await vi.waitFor(() =>
			expect(del).toHaveBeenCalledWith(
				'/api/v1/proxies/{id}',
				expect.objectContaining({
					params: { path: { id: 1 } },
					body: { replacementProxyId: 2 }
				})
			)
		);
	});

	it('shows invalid and environment-managed proxies and makes their fields read-only', async () => {
		const managed: Proxy = {
			...work,
			id: 3,
			name: 'Default',
			overridden: ['url', 'bypassLocal']
		};
		const broken: Proxy = {
			...home,
			address: null,
			urlInvalid: true
		};
		get.mockResolvedValue({ data: [managed, broken], error: undefined } as never);
		render(ProxySection, {}, { wrapper: QueryWrapper });

		const managedRow = (await screen.findByText('Default')).closest('tr');
		if (!managedRow) throw new Error('The managed proxy row did not render.');
		expect(within(managedRow).getByText('Set by environment')).toBeTruthy();
		const remove = within(managedRow).getByRole('button', { name: 'Remove' }) as HTMLButtonElement;
		expect(remove.disabled).toBe(true);

		const brokenRow = screen.getByText('Home').closest('tr');
		if (!brokenRow) throw new Error('The invalid proxy row did not render.');
		expect(within(brokenRow).getByText('Invalid URL')).toBeTruthy();
		expect(within(brokenRow).getByText('—')).toBeTruthy();

		await fireEvent.click(within(managedRow).getByRole('button', { name: 'Edit' }));
		const dialog = await screen.findByRole('dialog');
		expect((within(dialog).getByLabelText('Name') as HTMLInputElement).readOnly).toBe(true);
		expect((within(dialog).getByLabelText('Proxy URL') as HTMLInputElement).readOnly).toBe(true);
		expect(
			(within(dialog).getByLabelText('Skip the proxy for local addresses') as HTMLButtonElement)
				.disabled
		).toBe(true);
		expect(within(dialog).getByText('UNSEENARR_SETTING_PROXY_URL')).toBeTruthy();
		expect(
			(within(dialog).getByRole('button', { name: 'Save' }) as HTMLButtonElement).disabled
		).toBe(true);
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));

		await fireEvent.click(within(brokenRow).getByRole('button', { name: 'Edit' }));
		const brokenDialog = await screen.findByRole('dialog');
		expect(within(brokenDialog).getByText('The stored URL is not valid.')).toBeTruthy();
		expect(
			(within(brokenDialog).getByRole('button', { name: 'Save' }) as HTMLButtonElement).disabled
		).toBe(false);
	});
});

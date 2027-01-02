// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import IndexerFormDialog from '#lib/components/indexer-form-dialog.svelte';
import type { Indexer } from '#lib/indexers.js';
import type { Proxy } from '#lib/proxy.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { POST: vi.fn(), PATCH: vi.fn() }
}));

const post = vi.mocked(api.POST);
const patch = vi.mocked(api.PATCH);

const existing: Indexer = {
	id: 7,
	name: 'Tracker',
	kind: 'torznab',
	url: 'http://prowlarr:9696/1/api',
	hasApiKey: true,
	apiKeyMustBeReentered: false,
	categories: [2000],
	tvCategories: [5000],
	priority: 10,
	proxyId: null,
	minimumDelaySeconds: 0,
	queryLimit: 0,
	queryLimitPeriod: 'day',
	grabLimit: 0,
	grabLimitPeriod: 'day',
	requestTimeoutSeconds: 30,
	minimumSeeders: 5,
	seedRatio: 1.5,
	seedTimeMinutes: 120,
	seasonPackSeedTimeMinutes: 240,
	seedRule: 'both',
	consecutiveFailures: 0,
	backoffUntil: null,
	enabled: true,
	enableRss: true,
	enableAutomaticSearch: true,
	enableInteractiveSearch: true,
	enableCrossSeed: false,
	preferMagnet: true,
	tags: [],
	createdAt: '2026-11-25T00:00:00.000Z'
};

const proxy: Proxy = {
	id: 4,
	name: 'Work',
	address: 'socks5h://proxy.example:1080',
	hasCredentials: false,
	urlMustBeReentered: false,
	urlInvalid: false,
	bypassLocal: true,
	indexerCount: 1,
	overridden: []
};

async function chooseSelect(id: string, label: string) {
	const trigger = document.getElementById(id);
	if (!trigger) throw new Error(`Missing select ${id}`);
	await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
	const option = await screen.findByRole('option', { name: label });
	await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
	await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
}

beforeEach(async () => {
	await setup();
});

afterEach(() => {
	cleanup();
	vi.clearAllMocks();
});

describe('indexer-form-dialog', () => {
	it('types, changes and empties priority and minimum delay with alerts', async () => {
		post.mockResolvedValue({ data: {}, error: undefined } as never);
		render(IndexerFormDialog, { props: { open: true, indexer: null } }, { wrapper: QueryWrapper });
		await screen.findByLabelText('Name');

		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Tracker' } });
		await fireEvent.input(screen.getByLabelText('Torznab URL'), {
			target: { value: 'http://prowlarr:9696/1/api' }
		});
		await fireEvent.input(screen.getByLabelText('API key'), { target: { value: 'secret' } });
		const priority = screen.getByLabelText('Priority') as HTMLInputElement;
		const delay = screen.getByLabelText('Minimum delay (seconds)') as HTMLInputElement;
		const save = screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement;
		expect(priority.value).toBe('25');
		expect(delay.value).toBe('0');
		expect(save.disabled).toBe(false);

		await fireEvent.input(priority, { target: { value: '12' } });
		await fireEvent.input(delay, { target: { value: '30' } });
		expect(priority.value).toBe('12');
		expect(delay.value).toBe('30');
		await fireEvent.input(priority, { target: { value: '15' } });
		await fireEvent.input(delay, { target: { value: '45' } });
		expect(priority.value).toBe('15');
		expect(delay.value).toBe('45');
		expect(save.disabled).toBe(false);

		await fireEvent.input(priority, { target: { value: '' } });
		expect(priority.value).toBe('');
		expect(save.disabled).toBe(true);
		expect((await screen.findByRole('alert')).textContent).toContain('Priority');

		await fireEvent.input(priority, { target: { value: '15' } });
		await fireEvent.input(delay, { target: { value: '' } });
		expect(delay.value).toBe('');
		expect(save.disabled).toBe(true);
		expect((await screen.findByRole('alert')).textContent).toContain('Minimum delay');

		await fireEvent.input(delay, { target: { value: '45' } });
		expect(save.disabled).toBe(false);
		await fireEvent.click(save);

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith(
				'/api/v1/indexers',
				expect.objectContaining({
					body: expect.objectContaining({
						name: 'Tracker',
						priority: 15,
						minimumDelaySeconds: 45
					})
				})
			)
		);
	});

	it('sets query and grab limits with their periods and a request timeout', async () => {
		post.mockResolvedValue({ data: {}, error: undefined } as never);
		render(IndexerFormDialog, { props: { open: true, indexer: null } }, { wrapper: QueryWrapper });
		await screen.findByLabelText('Name');
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Tracker' } });
		await fireEvent.input(screen.getByLabelText('Torznab URL'), {
			target: { value: 'http://prowlarr:9696/1/api' }
		});
		await fireEvent.input(screen.getByLabelText('API key'), { target: { value: 'secret' } });
		const queryLimit = screen.getByLabelText('Query limit') as HTMLInputElement;
		const grabLimit = screen.getByLabelText('Grab limit') as HTMLInputElement;
		const timeout = screen.getByLabelText('Request timeout (seconds)') as HTMLInputElement;
		expect(queryLimit.value).toBe('0');
		expect(grabLimit.value).toBe('0');
		expect(timeout.value).toBe('30');
		await fireEvent.input(queryLimit, { target: { value: '100' } });
		await chooseSelect('indexer-query-limit-period', 'Per hour');
		await vi.waitFor(() =>
			expect(screen.getByRole('combobox', { name: 'Query limit period' }).textContent).toContain(
				'Per hour'
			)
		);
		await fireEvent.input(grabLimit, { target: { value: '10' } });
		await fireEvent.input(timeout, { target: { value: '45' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith(
				'/api/v1/indexers',
				expect.objectContaining({
					body: expect.objectContaining({
						queryLimit: 100,
						queryLimitPeriod: 'hour',
						grabLimit: 10,
						grabLimitPeriod: 'day',
						requestTimeoutSeconds: 45
					})
				})
			)
		);
	});

	it('chooses a proxy and saves the assignment', async () => {
		patch.mockResolvedValue({ data: existing } as never);
		render(
			IndexerFormDialog,
			{ props: { open: true, indexer: existing, proxies: [proxy] } },
			{ wrapper: QueryWrapper }
		);
		await screen.findByLabelText('Name');
		expect(screen.getByRole('combobox', { name: 'Proxy' }).textContent).toContain('No proxy');
		await chooseSelect('indexer-proxy', 'Work');
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith(
				'/api/v1/indexers/{id}',
				expect.objectContaining({
					params: { path: { id: existing.id } },
					body: expect.objectContaining({ proxyId: 4 })
				})
			)
		);
	});

	it('keeps the stored proxy assignment when saving another field', async () => {
		patch.mockResolvedValue({ data: existing } as never);
		render(
			IndexerFormDialog,
			{
				props: {
					open: true,
					indexer: { ...existing, proxyId: 4 },
					proxies: [proxy]
				}
			},
			{ wrapper: QueryWrapper }
		);
		await screen.findByLabelText('Name');
		expect(screen.getByRole('combobox', { name: 'Proxy' }).textContent).toContain('Work');
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Renamed' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith(
				'/api/v1/indexers/{id}',
				expect.objectContaining({
					params: { path: { id: existing.id } },
					body: expect.objectContaining({ name: 'Renamed', proxyId: 4 })
				})
			)
		);
	});

	it('saves seed goals and the magnet preference for a new indexer', async () => {
		post.mockResolvedValue({ data: {}, error: undefined } as never);
		render(IndexerFormDialog, { props: { open: true, indexer: null } }, { wrapper: QueryWrapper });
		await screen.findByLabelText('Name');

		const minSeeders = screen.getByLabelText('Minimum seeders') as HTMLInputElement;
		const ratio = screen.getByLabelText('Seed ratio') as HTMLInputElement;
		const seedTime = screen.getByLabelText('Seed time (minutes)') as HTMLInputElement;
		const packTime = screen.getByLabelText(
			'Season pack seed time (minutes)'
		) as HTMLInputElement;
		const magnet = screen.getByRole('switch', { name: 'Prefer magnet link' }) as HTMLElement;
		expect(minSeeders.value).toBe('');
		expect(ratio.value).toBe('');
		expect(seedTime.value).toBe('');
		expect(packTime.value).toBe('');
		expect(magnet.getAttribute('aria-checked')).toBe('true');

		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Tracker' } });
		await fireEvent.input(screen.getByLabelText('Torznab URL'), {
			target: { value: 'http://prowlarr:9696/1/api' }
		});
		await fireEvent.input(screen.getByLabelText('API key'), { target: { value: 'secret' } });
		await fireEvent.input(minSeeders, { target: { value: '4' } });
		await fireEvent.input(ratio, { target: { value: '1.5' } });
		await fireEvent.input(seedTime, { target: { value: '90' } });
		await fireEvent.input(packTime, { target: { value: '360' } });
		await chooseSelect('indexer-seed-rule', 'Either ratio or time');
		await fireEvent.click(magnet);
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith(
				'/api/v1/indexers',
				expect.objectContaining({
					body: expect.objectContaining({
						minimumSeeders: 4,
						seedRatio: 1.5,
						seedTimeMinutes: 90,
						seasonPackSeedTimeMinutes: 360,
						seedRule: 'either',
						preferMagnet: false
					})
				})
			)
		);
	});

	it('loads seed goals and sends null when they are emptied', async () => {
		patch.mockResolvedValue({ data: existing } as never);
		render(
			IndexerFormDialog,
			{ props: { open: true, indexer: existing } },
			{ wrapper: QueryWrapper }
		);
		await screen.findByLabelText('Name');

		const minSeeders = screen.getByLabelText('Minimum seeders') as HTMLInputElement;
		const ratio = screen.getByLabelText('Seed ratio') as HTMLInputElement;
		const seedTime = screen.getByLabelText('Seed time (minutes)') as HTMLInputElement;
		const packTime = screen.getByLabelText(
			'Season pack seed time (minutes)'
		) as HTMLInputElement;
		expect(minSeeders.value).toBe('5');
		expect(ratio.value).toBe('1.5');
		expect(seedTime.value).toBe('120');
		expect(packTime.value).toBe('240');

		await fireEvent.input(minSeeders, { target: { value: '' } });
		await fireEvent.input(ratio, { target: { value: '' } });
		await fireEvent.input(seedTime, { target: { value: '' } });
		await fireEvent.input(packTime, { target: { value: '' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith(
				'/api/v1/indexers/{id}',
				expect.objectContaining({
					params: { path: { id: existing.id } },
					body: expect.objectContaining({
						minimumSeeders: null,
						seedRatio: null,
						seedTimeMinutes: null,
						seasonPackSeedTimeMinutes: null,
						preferMagnet: true
					})
				})
			)
		);
	});

	it('invalidates the indexer list and statistics after saving', async () => {
		const client = new QueryClient();
		client.setQueryData(['indexers'], []);
		client.setQueryData(['indexer-statistics'], {});
		post.mockResolvedValue({ data: {}, error: undefined } as never);
		render(
			IndexerFormDialog,
			{ props: { open: true, indexer: null } },
			{ wrapper: QueryWrapper, wrapperProps: { client } }
		);
		await screen.findByLabelText('Name');
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Tracker' } });
		await fireEvent.input(screen.getByLabelText('Torznab URL'), {
			target: { value: 'http://prowlarr:9696/1/api' }
		});
		await fireEvent.input(screen.getByLabelText('API key'), { target: { value: 'secret' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));
		await vi.waitFor(() =>
			expect(client.getQueryState(['indexer-statistics'])?.isInvalidated).toBe(true)
		);
		expect(client.getQueryState(['indexers'])?.isInvalidated).toBe(true);
	});

	it('blocks a save with a negative seed goal and shows the error', async () => {
		post.mockResolvedValue({ data: {}, error: undefined } as never);
		render(IndexerFormDialog, { props: { open: true, indexer: null } }, { wrapper: QueryWrapper });
		await screen.findByLabelText('Name');
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Tracker' } });
		await fireEvent.input(screen.getByLabelText('Torznab URL'), {
			target: { value: 'http://prowlarr:9696/1/api' }
		});
		await fireEvent.input(screen.getByLabelText('API key'), { target: { value: 'secret' } });
		await fireEvent.input(screen.getByLabelText('Minimum seeders'), { target: { value: '-1' } });

		const save = screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement;
		expect(save.disabled).toBe(true);
		expect((await screen.findByRole('alert')).textContent).toContain('Minimum seeders');
	});

	it('hides the cross-seed switch for newznab indexers', async () => {
		render(
			IndexerFormDialog,
			{ props: { open: true, indexer: { ...existing, kind: 'newznab' } } },
			{ wrapper: QueryWrapper }
		);
		await screen.findByLabelText('Name');
		expect(screen.queryByLabelText('Cross-seed')).toBeNull();
	});

	it('shows the cross-seed switch for torznab indexers', async () => {
		render(IndexerFormDialog, { props: { open: true, indexer: existing } }, { wrapper: QueryWrapper });
		await screen.findByLabelText('Name');
		expect(screen.getByLabelText('Cross-seed')).toBeTruthy();
	});
});

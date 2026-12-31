// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import SearchPage from './+page.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

type Listener = (event: MessageEvent<string>) => void;

class MockEventSource {
	static instances: MockEventSource[] = [];
	readonly url: string;
	onerror: (() => void) | null = null;
	closed = false;
	private listeners = new Map<string, Set<Listener>>();

	constructor(url: string) {
		this.url = url;
		MockEventSource.instances.push(this);
	}

	addEventListener(type: string, listener: Listener): void {
		const bucket = this.listeners.get(type) ?? new Set<Listener>();
		bucket.add(listener);
		this.listeners.set(type, bucket);
	}

	close(): void {
		this.closed = true;
	}

	emit(type: string, payload: unknown): void {
		const event = new MessageEvent(type, { data: JSON.stringify(payload) });
		for (const listener of this.listeners.get(type) ?? []) listener(event);
	}

	fail(): void {
		this.onerror?.();
	}
}

const originalEventSource = globalThis.EventSource;

const release = {
	id: 'r1',
	guid: 'r1',
	title: 'The.Matrix.1999.1080p.BluRay.x264-ALPHA',
	indexerId: 1,
	indexerName: 'Alpha',
	size: 10 * 1024 ** 3,
	seeders: 40,
	leechers: 2,
	ageHours: 12,
	protocol: 'torrent',
	categories: [2000],
	freeleech: true,
	passwordProtected: false,
	libraryMatches: [{ kind: 'movie' as const, id: 7, title: 'The Matrix', year: 1999 }]
};

beforeEach(async () => {
	await setup();
	MockEventSource.instances = [];
	globalThis.EventSource = MockEventSource as unknown as typeof EventSource;
	session.me = {
		user: {
			id: 'u1',
			name: 'Member',
			email: 'member@example.com',
			twoFactorEnabled: false,
			twoFactorRequired: false
		},
		roles: [],
		isOwner: false,
		permissions: ['search:run', 'release:grab', 'queue:manage'],
		scopedPermissions: []
	};
	get.mockResolvedValue({
		data: {
			indexers: [
				{ id: 1, name: 'Alpha' },
				{ id: 2, name: 'Beta' }
			],
			categories: [{ id: 2000, name: 'Movies' }]
		},
		error: undefined,
		response: { status: 200 }
	} as never);
	post.mockResolvedValue({
		data: { downloadClientId: 1, clientDownloadId: 'hash' },
		error: undefined,
		response: { status: 200 }
	} as never);
});

afterEach(() => {
	cleanup();
	globalThis.EventSource = originalEventSource;
	session.me = null;
	vi.clearAllMocks();
});

describe('SearchPage', () => {
	it('streams results, shows indexer errors and grabs a matched or standalone release', async () => {
		render(SearchPage, {}, { wrapper: QueryWrapper });
		await waitFor(() =>
			expect(get).toHaveBeenCalledWith('/api/v1/releases/search/options')
		);
		expect(screen.getByText(/Start with a title or release name/)).toBeTruthy();

		await fireEvent.input(screen.getByLabelText('Search text'), {
			target: { value: 'matrix' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Search' }));

		expect(MockEventSource.instances).toHaveLength(1);
		const stream = MockEventSource.instances[0]!;
		expect(stream.url).toBe('/api/v1/releases/search?query=matrix');

		const second = {
			...release,
			id: 'r2',
			guid: 'r2',
			title: 'The.Matrix.1999.720p.WEB-DL',
			size: 5 * 1024 ** 3,
			seeders: 5,
			ageHours: 30,
			libraryMatches: []
		};
		stream.emit('indexer', {
			indexerId: 1,
			indexerName: 'Alpha',
			releases: [release, second],
			error: null
		});
		stream.emit('indexer', {
			indexerId: 2,
			indexerName: 'Beta',
			releases: [],
			error: {
				indexerId: 2,
				indexerName: 'Beta',
				message: 'the indexer returned an error',
				backoffUntil: null,
				consecutiveFailures: null
			}
		});
		stream.emit('done', { indexers: 2 });

		expect(await screen.findByText(release.title)).toBeTruthy();
		expect(screen.getByText(second.title)).toBeTruthy();
		expect(screen.getByRole('alert').textContent).toContain('the indexer returned an error');
		expect(stream.closed).toBe(true);
		expect(screen.getByText('10.0 GB')).toBeTruthy();
		expect(screen.getByText('12 h')).toBeTruthy();

		await fireEvent.click(screen.getByRole('button', { name: 'Grab for The Matrix (1999)' }));
		await waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/releases/grab', {
				body: { id: 'r1', movieId: 7 }
			})
		);
		expect(
			await screen.findByText('Grabbed The.Matrix.1999.1080p.BluRay.x264-ALPHA for The Matrix. Track it in Activity.')
		).toBeTruthy();

		await fireEvent.click(screen.getByLabelText(`Select ${second.title}`));
		await fireEvent.click(screen.getByRole('button', { name: 'Grab selected (1)' }));
		await waitFor(() =>
			expect(post).toHaveBeenLastCalledWith('/api/v1/releases/grab', {
				body: { id: 'r2' }
			})
		);
	});

	it('filters by seeders and reports a failed stream', async () => {
		render(SearchPage, {}, { wrapper: QueryWrapper });
		await waitFor(() =>
			expect(get).toHaveBeenCalledWith('/api/v1/releases/search/options')
		);
		await fireEvent.input(screen.getByLabelText('Search text'), {
			target: { value: 'matrix' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Search' }));
		const stream = MockEventSource.instances[0]!;
		stream.emit('indexer', {
			indexerId: 1,
			indexerName: 'Alpha',
			releases: [release],
			error: null
		});
		stream.emit('done', { indexers: 1 });
		expect(await screen.findByText(release.title)).toBeTruthy();

		await fireEvent.input(screen.getByLabelText('Min seeders'), { target: { value: '50' } });
		expect(screen.queryByText(release.title)).toBeNull();
		expect(screen.getByText('No results pass these filters.')).toBeTruthy();

		await fireEvent.click(screen.getByRole('button', { name: 'Search' }));
		const failed = MockEventSource.instances[1]!;
		failed.fail();
		expect(
			await screen.findByText('The search stream ended before every indexer answered.')
		).toBeTruthy();
	});

	it('grabs only the visible selected rows and stops a pending stream', async () => {
		render(SearchPage, {}, { wrapper: QueryWrapper });
		await waitFor(() =>
			expect(get).toHaveBeenCalledWith('/api/v1/releases/search/options')
		);
		await fireEvent.input(screen.getByLabelText('Search text'), {
			target: { value: 'matrix' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Search' }));
		const stream = MockEventSource.instances[0]!;
		expect(await screen.findByRole('button', { name: 'Stop' })).toBeTruthy();
		const second = {
			...release,
			id: 'r2',
			guid: 'r2',
			title: 'The.Matrix.1999.720p.WEB-DL',
			seeders: 5,
			libraryMatches: []
		};
		stream.emit('indexer', {
			indexerId: 1,
			indexerName: 'Alpha',
			releases: [release, second],
			error: null
		});
		stream.emit('done', { indexers: 1 });
		expect(await screen.findByText(release.title)).toBeTruthy();

		await fireEvent.click(screen.getByLabelText(`Select ${release.title}`));
		await fireEvent.click(screen.getByLabelText(`Select ${second.title}`));
		await fireEvent.input(screen.getByLabelText('Min seeders'), { target: { value: '10' } });
		expect(await screen.findByRole('button', { name: 'Grab selected (1)' })).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: 'Grab selected (1)' }));
		await waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/releases/grab', {
				body: { id: release.id }
			})
		);
		expect(post).toHaveBeenCalledTimes(1);
		expect(screen.getAllByRole('button', { name: 'Grabbed' })).toHaveLength(1);
		expect(
			screen.getByRole('button', { name: 'Grab for The Matrix (1999)' })
		).toBeTruthy();

		await fireEvent.click(screen.getByRole('button', { name: 'Search' }));
		expect(await screen.findByRole('button', { name: 'Stop' })).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: 'Stop' }));
		expect(await screen.findByText('Search stopped.')).toBeTruthy();
		expect(screen.queryByRole('button', { name: 'Stop' })).toBeNull();
	});

	it('shows no access without search:run', () => {
		session.me = { ...session.me!, permissions: [] };
		render(SearchPage, {}, { wrapper: QueryWrapper });
		expect(screen.getByText('No access')).toBeTruthy();
		expect(get).not.toHaveBeenCalled();
	});
});

// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import type { WantedItem, WantedPage } from '#lib/wanted.js';
import WantedPageView from './+page.svelte';

vi.mock('$app/paths', () => ({
	resolve: (path: string, params?: Record<string, string>) => {
		let resolved = (path.startsWith('/') ? path : `/${path}`).replace('/(app)', '');
		for (const [key, value] of Object.entries(params ?? {})) {
			resolved = resolved.replace(`[${key}]`, value);
		}
		return resolved;
	}
}));
vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

type MovieItem = Extract<WantedItem, { kind: 'movie' }>;
type EpisodeItem = Extract<WantedItem, { kind: 'episode' }>;

const movie: MovieItem = {
	kind: 'movie',
	movieId: 12,
	movieProfileId: 4,
	title: 'The Matrix',
	year: 1999,
	qualityProfileId: 2,
	qualityProfileName: 'HD Movies',
	state: 'missing'
};

const episode: EpisodeItem = {
	kind: 'episode',
	showId: 7,
	showProfileId: 9,
	episodeId: 33,
	title: 'Example Show',
	year: 2020,
	seasonNumber: 1,
	episodeNumber: 2,
	episodeTitle: 'The Second',
	qualityProfileId: 3,
	qualityProfileName: 'TV HD',
	state: 'belowCutoff'
};

function pageData(page: number): WantedPage {
	return {
		items:
			page === 1
				? [movie, episode]
				: [
						{
							...movie,
							movieId: 13,
							movieProfileId: 5,
							title: 'The Matrix Reloaded'
						}
					],
		page,
		pageSize: 50,
		total: 120
	};
}

beforeEach(async () => {
	await setup();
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
		permissions: ['library:read', 'search:run'],
		scopedPermissions: []
	};
	get.mockImplementation((async (
		path: string,
		options?: { params?: { query?: { page?: number } } }
	) => {
		if (path === '/api/v1/wanted') {
			return {
				data: pageData(options?.params?.query?.page ?? 1),
				error: undefined,
				response: { status: 200 }
			};
		}
		throw new Error(`Unexpected GET ${path}`);
	}) as never);
	post.mockResolvedValue({
		data: { searched: 1, grabbed: 1 },
		error: undefined,
		response: { status: 200 }
	} as never);
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('WantedPage', () => {
	it('lists movies and episodes with their state and pages on the server', async () => {
		render(WantedPageView, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('The Matrix')).toBeTruthy();
		expect(get).toHaveBeenCalledWith('/api/v1/wanted', {
			params: { query: { page: 1, pageSize: 50 } }
		});
		expect(screen.getByText('120 items')).toBeTruthy();
		expect(screen.getByText('The Matrix').closest('a')?.getAttribute('href')).toBe(
			'/library/12'
		);
		expect(screen.getByText('S01E02 The Second')).toBeTruthy();
		expect(screen.getByText('Example Show').closest('a')?.getAttribute('href')).toBe('/shows/7');
		expect(screen.getByText('HD Movies')).toBeTruthy();
		expect(screen.getByText('TV HD')).toBeTruthy();
		expect(screen.getByText('Missing')).toBeTruthy();
		expect(screen.getByText('Below cutoff')).toBeTruthy();
		expect(screen.getByText('Page 1 of 3')).toBeTruthy();
		expect(
			(screen.getByRole('button', { name: 'Previous' }) as HTMLButtonElement).disabled
		).toBe(true);

		await fireEvent.click(screen.getByRole('button', { name: 'Next' }));

		expect(await screen.findByText('The Matrix Reloaded')).toBeTruthy();
		expect(get).toHaveBeenLastCalledWith('/api/v1/wanted', {
			params: { query: { page: 2, pageSize: 50 } }
		});
		expect(screen.getByText('Page 2 of 3')).toBeTruthy();
	});

	it('searches one item and reports the result', async () => {
		render(WantedPageView, {}, { wrapper: QueryWrapper });

		const row = (await screen.findByText('The Matrix')).closest('tr');
		if (!row) throw new Error('The movie row did not render.');
		await fireEvent.click(within(row).getByRole('button', { name: 'Search' }));

		await waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/wanted/search', {
				body: {
					items: [{ kind: 'movie', movieId: 12, movieProfileId: 4 }]
				}
			})
		);
		expect(await screen.findByText('Searched 1 search and grabbed 1 release.')).toBeTruthy();
		await waitFor(() => expect(get).toHaveBeenCalledTimes(2));
	});

	it('searches every selected row on the page', async () => {
		render(WantedPageView, {}, { wrapper: QueryWrapper });
		await screen.findByText('The Matrix');

		await fireEvent.click(screen.getByLabelText('Select all on this page'));
		await fireEvent.click(screen.getByRole('button', { name: 'Search selected (2)' }));

		await waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/wanted/search', {
				body: {
					items: [
						{ kind: 'movie', movieId: 12, movieProfileId: 4 },
						{ kind: 'episode', episodeId: 33, showProfileId: 9 }
					]
				}
			})
		);
		await waitFor(() =>
			expect(screen.getByLabelText('Select all on this page').getAttribute('aria-checked')).toBe(
				'false'
			)
		);
	});

	it('toggles a single selected row', async () => {
		render(WantedPageView, {}, { wrapper: QueryWrapper });
		await screen.findByText('The Matrix');

		await fireEvent.click(screen.getByLabelText('Select Example Show S01E02'));
		expect(screen.getByRole('button', { name: 'Search selected (1)' })).toBeTruthy();
		await fireEvent.click(screen.getByLabelText('Select Example Show S01E02'));
		expect(
			(screen.getByRole('button', { name: 'Search selected' }) as HTMLButtonElement).disabled
		).toBe(true);
	});

	it('hides the search controls without search:run', async () => {
		session.me = { ...session.me!, permissions: ['library:read'] };

		render(WantedPageView, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('The Matrix')).toBeTruthy();
		expect(screen.queryByRole('button', { name: 'Search selected' })).toBeNull();
		expect(screen.queryByRole('button', { name: 'Search' })).toBeNull();
		expect(screen.queryByLabelText('Select The Matrix')).toBeNull();
		const headers = screen.getAllByRole('columnheader').map((header) => header.textContent);
		expect(headers).not.toContain('Search');
	});

	it('shows no access without library:read', async () => {
		session.me = { ...session.me!, permissions: [] };

		render(WantedPageView, {}, { wrapper: QueryWrapper });

		expect(screen.getByText('No access')).toBeTruthy();
		expect(get).not.toHaveBeenCalled();
	});
});

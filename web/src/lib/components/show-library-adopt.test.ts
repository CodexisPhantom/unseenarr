// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import ShowLibraryAdopt from '#lib/components/show-library-adopt.svelte';
import { session, type Permission } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

type Profile = { id: number; name: string; mediaKind: string };

const rootFolder = { id: 1, path: '/tv', mediaKind: 'show' };
const movieFolder = { id: 2, path: '/movies', mediaKind: 'movie' };
const anyProfile: Profile = { id: 10, name: 'Any', mediaKind: 'show' };
const kidsProfile: Profile = { id: 11, name: 'Kids', mediaKind: 'show' };
const movieProfile: Profile = { id: 5, name: 'HD-1080p', mediaKind: 'movie' };
const folder = {
	folderName: 'Test Show',
	title: 'Test Show',
	year: 2020,
	status: 'matched',
	tmdbId: 1001,
	tvdbId: 2001,
	matchTitle: 'Test Show',
	matchYear: 2020,
	posterPath: null,
	seasonFolder: true,
	files: [
		{
			relativePath: 'Season 1/Test Show - S01E01 - Pilot WEBDL-1080p.mkv',
			size: 3000,
			episodes: [{ seasonNumber: 1, episodeNumber: 1 }]
		}
	]
};

function signIn(permissions: Permission[]) {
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
		permissions,
		scopedPermissions: []
	};
}

function mockGet(profiles: () => unknown) {
	get.mockImplementation((async (path: string) => {
		if (path === '/api/v1/root-folders')
			return { data: [movieFolder, rootFolder], error: undefined };
		if (path === '/api/v1/quality-profiles') return await profiles();
		throw new Error(`Unexpected GET ${path}`);
	}) as never);
}

function mockPost() {
	post.mockImplementation((async (path: string) => {
		if (path === '/api/v1/library/shows/scan') {
			return { data: { folders: [folder] }, error: undefined };
		}
		if (path === '/api/v1/library/shows/adopt') {
			return {
				data: {
					adopted: [
						{ folderName: 'Test Show', showId: 1, fileCount: 1, unmatchedFileCount: 0 }
					],
					failed: []
				},
				error: undefined
			};
		}
		throw new Error(`Unexpected POST ${path}`);
	}) as never);
}

async function renderAndScan() {
	mockPost();
	render(ShowLibraryAdopt, {}, { wrapper: QueryWrapper });
	const button = await screen.findByRole('button', { name: 'Scan' });
	await vi.waitFor(() => expect((button as HTMLButtonElement).disabled).toBe(false));
	await fireEvent.click(button);
	await screen.findByText('1 of 1 selected');
}

function profileSelect() {
	return screen.getByRole('combobox', { name: 'Quality profile' }) as HTMLButtonElement;
}

function adoptButton() {
	return screen.getByRole('button', { name: 'Adopt 1' }) as HTMLButtonElement;
}

beforeEach(async () => {
	await setup();
	signIn(['import:run', 'profiles:read']);
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('ShowLibraryAdopt', () => {
	it('does not ask for a root folder while root folders load', async () => {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/root-folders') return await new Promise(() => {});
			if (path === '/api/v1/quality-profiles')
				return { data: [anyProfile], error: undefined };
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		render(ShowLibraryAdopt, {}, { wrapper: QueryWrapper });

		expect(await screen.findByRole('combobox', { name: 'Root folder' })).toBeTruthy();
		expect(screen.queryByText('Add a show root folder in the settings first.')).toBeNull();
	});

	it('disables the profile select with a reason while profiles load', async () => {
		mockGet(() => new Promise(() => {}));
		await renderAndScan();

		const select = profileSelect();
		expect(select.disabled).toBe(true);
		expect(select.textContent).toContain('Loading…');
		expect(screen.getByText('Loading show quality profiles…')).toBeTruthy();
		expect(adoptButton().disabled).toBe(true);
	});

	it('shows an empty state and disables adoption when no show profile exists', async () => {
		mockGet(() => ({ data: [movieProfile], error: undefined }));
		await renderAndScan();

		expect(await screen.findByText(/No show quality profile exists/)).toBeTruthy();
		const select = profileSelect();
		expect(select.disabled).toBe(true);
		expect(select.textContent).toContain('No show profile');
		expect(adoptButton().disabled).toBe(true);
	});

	it('shows an error with Retry and disables adoption until the profiles load', async () => {
		let calls = 0;
		mockGet(() => {
			calls += 1;
			if (calls === 1) {
				return {
					data: undefined,
					error: { title: 'The profiles could not be loaded.' }
				};
			}
			return { data: [anyProfile], error: undefined };
		});
		await renderAndScan();

		expect(await screen.findByText('The profiles could not be loaded.')).toBeTruthy();
		const select = profileSelect();
		expect(select.disabled).toBe(true);
		expect(select.textContent).toContain('Profiles unavailable');
		expect(adoptButton().disabled).toBe(true);

		await fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
		await vi.waitFor(() => expect(calls).toBe(2));
		await vi.waitFor(() => expect(select.textContent).toContain('Any'));
		expect(select.disabled).toBe(false);
		expect(adoptButton().disabled).toBe(false);
	});

	it('derives the selected profile so a stale choice falls back to the loaded list', async () => {
		let calls = 0;
		mockGet(() => {
			calls += 1;
			return {
				data: calls === 1 ? [anyProfile, kidsProfile] : [kidsProfile],
				error: undefined
			};
		});
		await renderAndScan();

		const select = profileSelect();
		expect(select.textContent).toContain('Any');
		window.dispatchEvent(new Event('visibilitychange'));
		await vi.waitFor(() => expect(calls).toBeGreaterThan(1));
		await vi.waitFor(() => expect(select.textContent).toContain('Kids'));
		expect(select.disabled).toBe(false);

		await fireEvent.click(adoptButton());
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/library/shows/adopt', {
				body: {
					rootFolderId: 1,
					qualityProfileIds: [kidsProfile.id],
					monitored: true,
					monitorOption: 'all',
					monitorNewItems: 'all',
					shows: [{ folderName: 'Test Show', tmdbId: 1001, tvdbId: 2001 }]
				}
			})
		);
	});

	it('adopts with the default show profile when profiles:read is missing', async () => {
		signIn(['import:run']);
		let profileRequests = 0;
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/root-folders')
				return { data: [movieFolder, rootFolder], error: undefined };
			if (path === '/api/v1/quality-profiles') {
				profileRequests += 1;
				return { data: [anyProfile], error: undefined };
			}
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		await renderAndScan();

		expect(profileRequests).toBe(0);
		expect(screen.queryByRole('combobox', { name: 'Quality profile' })).toBeNull();
		expect(screen.getByText(/Choosing a profile needs/)).toBeTruthy();
		expect(adoptButton().disabled).toBe(false);

		await fireEvent.click(adoptButton());
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/library/shows/adopt', {
				body: {
					rootFolderId: 1,
					monitored: true,
					monitorOption: 'all',
					monitorNewItems: 'all',
					shows: [{ folderName: 'Test Show', tmdbId: 1001, tvdbId: 2001 }]
				}
			})
		);
	});
});

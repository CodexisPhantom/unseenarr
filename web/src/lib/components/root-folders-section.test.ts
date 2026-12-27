// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import type { components } from '#lib/api/schema.js';
import RootFoldersSection from '#lib/components/root-folders-section.svelte';
import { session, type Permission } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), PATCH: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

type RootFolder = components['schemas']['RootFolder'];
type Library = components['schemas']['Library'];
type RescanSummary = components['schemas']['RescanSummary'];
type ScopedPermission = components['schemas']['ScopedPermission'];

const libraries: Library[] = [
	{
		id: 1,
		name: 'Default',
		rootFolderIds: [1, 2],
		createdAt: '2026-11-25T00:00:00.000Z',
		updatedAt: '2026-11-25T00:00:00.000Z'
	},
	{
		id: 2,
		name: 'Kids',
		rootFolderIds: [3],
		createdAt: '2026-11-25T00:00:00.000Z',
		updatedAt: '2026-11-25T00:00:00.000Z'
	}
];

const movieFolder: RootFolder = {
	id: 1,
	path: '/movies',
	mediaKind: 'movie',
	libraryId: 1,
	accessible: true,
	freeSpace: 1024,
	unmappedFolders: [],
	createdAt: '2026-11-25T00:00:00.000Z'
};
const showFolder: RootFolder = {
	...movieFolder,
	id: 2,
	path: '/tv',
	mediaKind: 'show'
};
const kidsMovieFolder: RootFolder = {
	...movieFolder,
	id: 3,
	path: '/kids-movies',
	libraryId: 2
};

const summary: RescanSummary = {
	moviesScanned: 4,
	moviesSkipped: 1,
	filesRemoved: 2,
	filesUpdated: 3,
	filesAdded: 5,
	filesMatched: 1
};

function signIn(permissions: Permission[], scopedPermissions: ScopedPermission[]) {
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
		scopedPermissions
	};
}

function mockGet(folders: RootFolder[]) {
	get.mockImplementation((async (path: string) => {
		if (path === '/api/v1/root-folders') return { data: folders, error: undefined };
		if (path === '/api/v1/libraries') return { data: libraries, error: undefined };
		throw new Error(`Unexpected GET ${path}`);
	}) as never);
}

function rowFor(path: string): HTMLElement {
	const row = screen.getByText(path).closest('tr');
	if (!row) throw new Error(`No row for ${path}`);
	return row;
}

beforeEach(async () => {
	await setup();
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('RootFoldersSection', () => {
	it('offers rescan only for movie folders in a library with import:run', async () => {
		signIn(
			['settings:read', 'import:run'],
			[
				{ permission: 'settings:read', libraryIds: null },
				{ permission: 'import:run', libraryIds: [1] }
			]
		);
		mockGet([movieFolder, showFolder, kidsMovieFolder]);
		render(RootFoldersSection, {}, { wrapper: QueryWrapper });
		await screen.findByText('/movies');

		expect(within(rowFor('/movies')).getByRole('button', { name: 'Rescan' })).toBeTruthy();
		expect(within(rowFor('/tv')).queryByRole('button', { name: 'Rescan' })).toBeNull();
		expect(within(rowFor('/kids-movies')).queryByRole('button', { name: 'Rescan' })).toBeNull();
	});

	it('hides the actions column without settings:manage or import:run', async () => {
		signIn(['settings:read'], [{ permission: 'settings:read', libraryIds: null }]);
		mockGet([movieFolder]);
		render(RootFoldersSection, {}, { wrapper: QueryWrapper });
		await screen.findByText('/movies');

		expect(screen.queryByRole('columnheader', { name: 'Actions' })).toBeNull();
		expect(screen.queryByRole('button', { name: 'Rescan' })).toBeNull();
	});

	it('shows Remove but no Rescan for a settings manager without import:run', async () => {
		signIn(
			['settings:read', 'settings:manage'],
			[
				{ permission: 'settings:read', libraryIds: null },
				{ permission: 'settings:manage', libraryIds: null }
			]
		);
		mockGet([movieFolder]);
		render(RootFoldersSection, {}, { wrapper: QueryWrapper });
		await screen.findByText('/movies');

		expect(screen.getByRole('button', { name: 'Remove' })).toBeTruthy();
		expect(screen.queryByRole('button', { name: 'Rescan' })).toBeNull();
	});

	it('shows progress and then the counts returned by the rescan', async () => {
		signIn(
			['settings:read', 'import:run'],
			[
				{ permission: 'settings:read', libraryIds: null },
				{ permission: 'import:run', libraryIds: null }
			]
		);
		mockGet([movieFolder]);
		let resolveRescan: (value: unknown) => void = () => {};
		const pending = new Promise<unknown>((resolve) => {
			resolveRescan = resolve;
		});
		post.mockReturnValue(pending as never);
		render(RootFoldersSection, {}, { wrapper: QueryWrapper });
		await screen.findByText('/movies');

		await fireEvent.click(screen.getByRole('button', { name: 'Rescan' }));

		const scanning = screen.getByRole('button', { name: 'Rescanning…' }) as HTMLButtonElement;
		expect(scanning.disabled).toBe(true);
		expect(screen.getByRole('status').textContent).toContain('Rescanning files on disk');
		expect(post).toHaveBeenCalledWith('/api/v1/library/rescan', {
			body: { rootFolderId: 1 }
		});

		resolveRescan({ data: summary, error: undefined });

		await vi.waitFor(() => {
			expect(screen.getByRole('status').textContent).toContain(
				'Movies: 4 scanned, 1 skipped. Files: 2 removed, 3 updated, 5 added, 1 matched.'
			);
		});
		expect(screen.getByRole('button', { name: 'Rescan' })).toBeTruthy();
	});

	it('shows a route error to the user', async () => {
		signIn(
			['settings:read', 'import:run'],
			[
				{ permission: 'settings:read', libraryIds: null },
				{ permission: 'import:run', libraryIds: null }
			]
		);
		mockGet([movieFolder]);
		post.mockResolvedValue({
			data: undefined,
			error: {
				status: 422,
				title: 'Unprocessable Entity',
				detail: 'rootFolderId must be the id of a movie root folder'
			}
		} as never);
		render(RootFoldersSection, {}, { wrapper: QueryWrapper });
		await screen.findByText('/movies');

		await fireEvent.click(screen.getByRole('button', { name: 'Rescan' }));

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('rootFolderId must be the id of a movie root folder');
		expect(screen.queryByRole('status')).toBeNull();
		expect(screen.getByRole('button', { name: 'Rescan' })).toBeTruthy();
	});
});

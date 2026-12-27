// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import ManualImportPage from './+page.svelte';

vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`)
}));
vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

beforeEach(async () => {
	await setup();
	vi.clearAllMocks();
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
		permissions: ['import:run', 'library:read'],
		scopedPermissions: []
	};
	get.mockResolvedValue({
		data: [
			{
				id: 3,
				title: 'The Matrix',
				originalTitle: null,
				year: 1999
			}
		],
		error: undefined
	} as never);
	post.mockImplementation((async (path: string) => {
		if (path === '/api/v1/import/manual/scan') {
			return {
				data: {
					path: '/movies/incoming',
					files: [
						{
							path: 'film.mkv',
							name: 'film.mkv',
							size: 10,
							qualityId: 7,
							qualityName: 'Bluray-1080p'
						}
					]
				},
				error: undefined
			};
		}
		if (path === '/api/v1/import/manual') {
			return {
				data: {
					imported: [
						{
							path: 'film.mkv',
							targetKind: 'movie',
							targetId: 3,
							fileIds: [9],
							targets: ['/movies/The Matrix (1999)/film.mkv'],
							already: false,
							isUpgrade: false
						}
					],
					failed: []
				},
				error: undefined
			};
		}
		throw new Error(`Unexpected POST ${path}`);
	}) as never);
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.restoreAllMocks();
});

describe('ManualImportPage', () => {
	it('scans a folder, maps a movie and imports the file', async () => {
		render(ManualImportPage, {}, { wrapper: QueryWrapper });
		await fireEvent.input(screen.getByLabelText('Folder path'), {
			target: { value: '/movies/incoming' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Scan' }));
		const trigger = await screen.findByRole('combobox', { name: 'Movie for film.mkv' });
		await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
		const option = await screen.findByRole('option', { name: 'The Matrix (1999)' });
		await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		const button = screen.getByRole('button', { name: 'Import 1 file' }) as HTMLButtonElement;
		await vi.waitFor(() => expect(button.disabled).toBe(false));
		await fireEvent.click(button);

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/import/manual', {
				body: {
					path: '/movies/incoming',
					files: [{ path: 'film.mkv', targetKind: 'movie', movieId: 3 }]
				}
			})
		);
		expect(await screen.findByText('Import finished')).toBeTruthy();
	});
});

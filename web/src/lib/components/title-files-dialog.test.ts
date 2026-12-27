// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import TitleFilesDialog from '#lib/components/title-files-dialog.svelte';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

const changes = {
	dryRun: true,
	changes: [
		{
			kind: 'video' as const,
			oldPath: '/media/movies/Old.mkv',
			newPath: '/media/movies/New.mkv'
		},
		{
			kind: 'subtitle' as const,
			oldPath: '/media/movies/Old.en.srt',
			newPath: '/media/movies/New.en.srt'
		}
	]
};

beforeEach(async () => {
	await setup();
	vi.clearAllMocks();
});

afterEach(() => {
	cleanup();
});

describe('TitleFilesDialog', () => {
	it('lists old and new paths before applying a rename', async () => {
		post.mockImplementation((async (path: string, options: { body?: { dryRun?: boolean } }) => {
			if (path === '/api/v1/movies/{id}/rename') {
				return { data: { ...changes, dryRun: options.body?.dryRun }, error: undefined };
			}
			throw new Error(`Unexpected POST ${path}`);
		}) as never);
		render(
			TitleFilesDialog,
			{
				open: true,
				mode: 'rename',
				kind: 'movie',
				id: 4,
				title: 'The Matrix',
				rootFolderId: 1
			},
			{ wrapper: QueryWrapper }
		);

		expect(await screen.findByText('/media/movies/Old.mkv')).toBeTruthy();
		expect(screen.getByText('/media/movies/New.mkv')).toBeTruthy();
		expect(screen.getByText('/media/movies/Old.en.srt')).toBeTruthy();
		expect(screen.getByText(/2 paths will change/)).toBeTruthy();
		expect(post).toHaveBeenCalledWith('/api/v1/movies/{id}/rename', {
			params: { path: { id: 4 } },
			body: { dryRun: true }
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Rename' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/movies/{id}/rename', {
				params: { path: { id: 4 } },
				body: { dryRun: false }
			})
		);
	});

	it('shows a conflict from the preview and keeps Apply disabled', async () => {
		post.mockResolvedValue({
			data: undefined,
			error: { title: 'Conflict', detail: 'The destination already exists', status: 409 }
		} as never);
		render(
			TitleFilesDialog,
			{
				open: true,
				mode: 'rename',
				kind: 'show',
				id: 7,
				title: 'Test Show',
				rootFolderId: 1
			},
			{ wrapper: QueryWrapper }
		);

		expect(await screen.findByText('The destination already exists')).toBeTruthy();
		const apply = screen.getByRole('button', { name: 'Rename' }) as HTMLButtonElement;
		expect(apply.disabled).toBe(true);
	});

	it('previews and applies moving a show to the first other show root folder', async () => {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/root-folders/move-targets') {
				return {
					data: [
						{ id: 1, path: '/tv', mediaKind: 'show', libraryId: 1 },
						{ id: 3, path: '/tv-4k', mediaKind: 'show', libraryId: 1 }
					],
					error: undefined
				};
			}
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		post.mockImplementation((async (path: string) => {
			if (path === '/api/v1/shows/{id}/move') {
				return {
					data: {
						dryRun: true,
						changes: [
							{
								kind: 'folder',
								oldPath: '/tv/Pilot Show',
								newPath: `/tv-4k/Pilot Show`
							}
						]
					},
					error: undefined
				};
			}
			throw new Error(`Unexpected POST ${path}`);
		}) as never);
		render(
			TitleFilesDialog,
			{
				open: true,
				mode: 'move',
				kind: 'show',
				id: 9,
				title: 'Pilot Show',
				rootFolderId: 1
			},
			{ wrapper: QueryWrapper }
		);

		expect(await screen.findByText('/tv/Pilot Show')).toBeTruthy();
		expect(screen.getByText('/tv-4k/Pilot Show')).toBeTruthy();
		expect(get).toHaveBeenCalledWith('/api/v1/root-folders/move-targets', {
			params: { query: { mediaKind: 'show' } }
		});
		expect(post).toHaveBeenCalledWith('/api/v1/shows/{id}/move', {
			params: { path: { id: 9 } },
			body: { rootFolderId: 3, dryRun: true }
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Move' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/shows/{id}/move', {
				params: { path: { id: 9 } },
				body: { rootFolderId: 3, dryRun: false }
			})
		);
	});

	it('says when there is no other root folder to move to', async () => {
		get.mockResolvedValue({
			data: [{ id: 1, path: '/movies', mediaKind: 'movie', libraryId: 1 }],
			error: undefined
		} as never);
		render(
			TitleFilesDialog,
			{
				open: true,
				mode: 'move',
				kind: 'movie',
				id: 4,
				title: 'The Matrix',
				rootFolderId: 1
			},
			{ wrapper: QueryWrapper }
		);

		expect(
			await screen.findByText(
				'There is no other movie root folder this account can edit.'
			)
		).toBeTruthy();
		expect(post).not.toHaveBeenCalled();
		const apply = screen.getByRole('button', { name: 'Move' }) as HTMLButtonElement;
		expect(apply.disabled).toBe(true);
	});

	it('shows a failed apply without closing the dialog', async () => {
		post.mockImplementation((async (path: string, options: { body?: { dryRun?: boolean } }) => {
			if (options.body?.dryRun) return { data: changes, error: undefined };
			return {
				data: undefined,
				error: { title: 'Conflict', detail: 'The destination already exists', status: 409 }
			};
		}) as never);
		render(
			TitleFilesDialog,
			{
				open: true,
				mode: 'rename',
				kind: 'movie',
				id: 4,
				title: 'The Matrix',
				rootFolderId: 1
			},
			{ wrapper: QueryWrapper }
		);

		await screen.findByText('/media/movies/Old.mkv');
		await fireEvent.click(screen.getByRole('button', { name: 'Rename' }));
		expect(await screen.findByText('The destination already exists')).toBeTruthy();
		expect(screen.getByRole('dialog')).toBeTruthy();
	});
	it('clears a failure when the move target changes', async () => {
		get.mockResolvedValue({
			data: [
				{ id: 1, path: '/tv', mediaKind: 'show', libraryId: 1 },
				{ id: 3, path: '/tv-4k', mediaKind: 'show', libraryId: 1 },
				{ id: 4, path: '/tv-8k', mediaKind: 'show', libraryId: 1 }
			],
			error: undefined
		} as never);
		post.mockImplementation(
			(async (path: string, options: { body?: { dryRun?: boolean; rootFolderId?: number } }) => {
				if (path === '/api/v1/shows/{id}/move' && options.body?.dryRun) {
					return {
						data: {
							dryRun: true,
							changes: [
								{
									kind: 'folder',
									oldPath: '/tv/Pilot Show',
									newPath: `/tv-${options.body.rootFolderId === 4 ? '8k' : '4k'}/Pilot Show`
								}
							]
						},
						error: undefined
					};
				}
				if (path === '/api/v1/shows/{id}/move') {
					return {
						data: undefined,
						error: { title: 'Conflict', detail: 'The destination already exists', status: 409 }
					};
				}
				throw new Error(`Unexpected POST ${path}`);
			}) as never
		);
		render(
			TitleFilesDialog,
			{
				open: true,
				mode: 'move',
				kind: 'show',
				id: 9,
				title: 'Pilot Show',
				rootFolderId: 1
			},
			{ wrapper: QueryWrapper }
		);
		await screen.findByText('/tv-4k/Pilot Show');
		await fireEvent.click(screen.getByRole('button', { name: 'Move' }));
		expect(await screen.findByText('The destination already exists')).toBeTruthy();

		const trigger = screen.getByRole('combobox', { name: 'Target root folder' });
		await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
		const option = await screen.findByRole('option', { name: '/tv-8k' });
		await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });

		await vi.waitFor(() => {
			expect(screen.queryByText('The destination already exists')).toBeNull();
			expect(post).toHaveBeenCalledWith('/api/v1/shows/{id}/move', {
				params: { path: { id: 9 } },
				body: { rootFolderId: 4, dryRun: true }
			});
		});
	});

	it('invalidates root folders and the preview after applying', async () => {
		const invalidate = vi.spyOn(QueryClient.prototype, 'invalidateQueries');
		post.mockImplementation((async (path: string, options: { body?: { dryRun?: boolean } }) => {
			if (path === '/api/v1/movies/{id}/rename') {
				return { data: { ...changes, dryRun: options.body?.dryRun }, error: undefined };
			}
			throw new Error(`Unexpected POST ${path}`);
		}) as never);
		render(
			TitleFilesDialog,
			{
				open: true,
				mode: 'rename',
				kind: 'movie',
				id: 4,
				title: 'The Matrix',
				rootFolderId: 1
			},
			{ wrapper: QueryWrapper }
		);

		await screen.findByText('/media/movies/Old.mkv');
		await fireEvent.click(screen.getByRole('button', { name: 'Rename' }));
		await vi.waitFor(() => {
			expect(invalidate).toHaveBeenCalledWith({ queryKey: ['root-folders'] });
			expect(invalidate).toHaveBeenCalledWith({ queryKey: ['organize-preview'] });
		});
	});

	it('keeps the dialog open when outside interaction happens while applying', async () => {
		post.mockImplementation((async (path: string, options: { body?: { dryRun?: boolean } }) => {
			if (path !== '/api/v1/movies/{id}/rename') throw new Error(`Unexpected POST ${path}`);
			if (options.body?.dryRun) return { data: changes, error: undefined };
			return await new Promise(() => {});
		}) as never);
		render(
			TitleFilesDialog,
			{
				open: true,
				mode: 'rename',
				kind: 'movie',
				id: 4,
				title: 'The Matrix',
				rootFolderId: 1
			},
			{ wrapper: QueryWrapper }
		);

		await screen.findByText('/media/movies/Old.mkv');
		await fireEvent.click(screen.getByRole('button', { name: 'Rename' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/movies/{id}/rename', {
				params: { path: { id: 4 } },
				body: { dryRun: false }
			})
		);
		await fireEvent.pointerDown(document.body);
		await fireEvent.pointerUp(document.body);
		await fireEvent.click(document.body);
		expect(screen.getByRole('dialog')).toBeTruthy();
	});
});
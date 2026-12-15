// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import RequestCreateDialog from '#lib/components/request-create-dialog.svelte';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import type { MediaRequest, RequestLookupItem, RequestOptions } from '#lib/requests.js';

vi.mock('#lib/api/client.js', () => ({
	api: { POST: vi.fn(), GET: vi.fn() }
}));

const post = vi.mocked(api.POST);

afterEach(cleanup);
beforeEach(async () => {
	await setup();
	vi.clearAllMocks();
});

const result: RequestLookupItem = {
	targetKind: 'movie',
	tmdbId: 603,
	title: 'The Matrix',
	originalTitle: 'The Matrix',
	overview: '',
	year: 1999
};

const options: RequestOptions = {
	rootFolders: [
		{ id: 1, path: '/movies', mediaKind: 'movie', libraryId: 2, accessible: true },
		{ id: 2, path: '/shows', mediaKind: 'show', libraryId: 2, accessible: true }
	],
	qualityProfiles: [
		{ id: 10, name: 'HD-1080p', mediaKind: 'movie' },
		{ id: 11, name: 'Any', mediaKind: 'show' }
	]
};

const existing: MediaRequest[] = [
	{
		id: 7,
		targetKind: 'movie',
		title: 'The Matrix',
		libraryId: 2,
		requesterName: 'Member',
		state: 'pending',
		createdAt: '2026-12-10T12:00:00.000Z',
		updatedAt: '2026-12-10T12:00:00.000Z',
		tmdbId: 603
	}
];

async function renderDialog(oncreated = vi.fn()) {
	render(
		RequestCreateDialog,
		{ props: { open: true, result, options, existing, oncreated } },
		{ wrapper: QueryWrapper }
	);
	await screen.findByLabelText('Message');
	const form = document.querySelector('form');
	if (!form) throw new Error('The request form did not render.');
	return { form, oncreated };
}

function conflict(code: string, detail: string) {
	return {
		data: undefined,
		error: {
			type: `https://unseenarr.invalid/problems/${code}`,
			title: 'Conflict',
			status: 409,
			code,
			detail
		}
	};
}

describe('request-create-dialog', () => {
	it('sends the chosen root folder with the default profile and a trimmed message', async () => {
		const created: MediaRequest = { ...existing[0], id: 8 };
		post.mockResolvedValue({ data: created } as never);
		const { form, oncreated } = await renderDialog();
		await fireEvent.input(screen.getByLabelText('Message'), {
			target: { value: '  please add  ' }
		});
		await fireEvent.submit(form);

		await vi.waitFor(() => expect(oncreated).toHaveBeenCalledWith(created));
		expect(post).toHaveBeenCalledWith('/api/v1/requests', {
			body: {
				targetKind: 'movie',
				tmdbId: 603,
				rootFolderId: 1,
				message: 'please add'
			}
		});
	});

	it('shows the open request state on a duplicate conflict and keeps the dialog open', async () => {
		post.mockResolvedValue(conflict('request_already_open', 'already open') as never);
		const { form, oncreated } = await renderDialog();
		await fireEvent.submit(form);

		expect(
			await screen.findByText('A request for this title is already open in this library (Pending).')
		).toBeTruthy();
		expect(oncreated).not.toHaveBeenCalled();
		expect(screen.getByRole('button', { name: 'Send request' })).toBeTruthy();
	});

	it('shows the already-in-library conflict', async () => {
		post.mockResolvedValue(conflict('already_in_library', 'in library') as never);
		const { form } = await renderDialog();
		await fireEvent.submit(form);

		expect(await screen.findByText('This title is already in the library.')).toBeTruthy();
	});
});

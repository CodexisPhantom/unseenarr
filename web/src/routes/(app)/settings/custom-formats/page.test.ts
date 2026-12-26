// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import type { CustomFormat } from '#lib/custom-formats.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import CustomFormatsPage from './+page.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), PATCH: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

const testResult = {
	matchedFormats: [],
	parsed: {
		title: 'The Matrix',
		languages: [],
		qualityModifier: 0,
		source: 7
	},
	profileScores: []
};

const format: CustomFormat = {
	id: 3,
	name: 'x265',
	mediaKind: 'movie',
	includeCustomFormatWhenRenaming: true,
	trashSynced: false,
	createdAt: '2026-01-01T00:00:00.000Z',
	updatedAt: '2026-01-01T00:00:00.000Z',
	specifications: [
		{
			name: 'HEVC',
			implementation: 'ReleaseTitleSpecification',
			negate: false,
			required: true,
			fields: [{ name: 'value', value: 'hevc' as never }]
		}
	]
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
		permissions: ['profiles:read', 'profiles:manage'],
		scopedPermissions: []
	};
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('CustomFormatsPage', () => {
	it('edits a format stored in page state', async () => {
		get.mockResolvedValue({ data: [format], error: undefined } as never);
		render(CustomFormatsPage, {}, { wrapper: QueryWrapper });

		await fireEvent.click(await screen.findByRole('button', { name: 'Edit' }));

		expect(((await screen.findByLabelText('Name')) as HTMLInputElement).value).toBe('x265');
		expect((screen.getByLabelText('Condition name') as HTMLInputElement).value).toBe('HEVC');
		expect((screen.getByLabelText('Regular expression') as HTMLInputElement).value).toBe('hevc');
	});

	it('types, changes and empties the size and year in the tester', async () => {
		get.mockResolvedValue({ data: [], error: undefined } as never);
		post.mockResolvedValue({ data: testResult, error: undefined } as never);
		render(CustomFormatsPage, {}, { wrapper: QueryWrapper });

		await fireEvent.input(await screen.findByLabelText('Release name'), {
			target: { value: 'The.Matrix.1999.1080p.BluRay.x264-GROUP' }
		});
		const size = screen.getByLabelText('Size (GiB, optional)') as HTMLInputElement;
		const year = screen.getByLabelText('Movie year (optional)') as HTMLInputElement;
		await fireEvent.input(size, { target: { value: '15.5' } });
		await fireEvent.input(year, { target: { value: '1999' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Test release' }));

		await vi.waitFor(() =>
			expect(post).toHaveBeenLastCalledWith('/api/v1/custom-formats/test', {
				body: {
					releaseName: 'The.Matrix.1999.1080p.BluRay.x264-GROUP',
					sizeBytes: Math.round(15.5 * 1024 ** 3),
					movieYear: 1999
				}
			})
		);
		await vi.waitFor(() =>
			expect(
				(screen.getByRole('button', { name: 'Test release' }) as HTMLButtonElement).disabled
			).toBe(false)
		);

		await fireEvent.input(size, { target: { value: '20' } });
		await fireEvent.input(year, { target: { value: '2001' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Test release' }));

		await vi.waitFor(() =>
			expect(post).toHaveBeenLastCalledWith('/api/v1/custom-formats/test', {
				body: {
					releaseName: 'The.Matrix.1999.1080p.BluRay.x264-GROUP',
					sizeBytes: 20 * 1024 ** 3,
					movieYear: 2001
				}
			})
		);
		await vi.waitFor(() =>
			expect(
				(screen.getByRole('button', { name: 'Test release' }) as HTMLButtonElement).disabled
			).toBe(false)
		);

		await fireEvent.input(size, { target: { value: '' } });
		await fireEvent.input(year, { target: { value: '' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Test release' }));

		await vi.waitFor(() =>
			expect(post).toHaveBeenLastCalledWith('/api/v1/custom-formats/test', {
				body: {
					releaseName: 'The.Matrix.1999.1080p.BluRay.x264-GROUP',
					sizeBytes: undefined,
					movieYear: undefined
				}
			})
		);
	});

	it('blocks a size too large to convert to bytes', async () => {
		get.mockResolvedValue({ data: [], error: undefined } as never);
		render(CustomFormatsPage, {}, { wrapper: QueryWrapper });

		await fireEvent.input(await screen.findByLabelText('Release name'), {
			target: { value: 'The.Matrix.1999.1080p.BluRay.x264-GROUP' }
		});
		const size = screen.getByLabelText('Size (GiB, optional)') as HTMLInputElement;
		await fireEvent.input(size, { target: { value: '1e308' } });

		const button = screen.getByRole('button', { name: 'Test release' }) as HTMLButtonElement;
		expect(button.disabled).toBe(true);
		expect((await screen.findByRole('alert')).textContent).toContain('finite');
		await fireEvent.submit(size.closest('form') as HTMLFormElement);
		expect(post).not.toHaveBeenCalled();
	});
});

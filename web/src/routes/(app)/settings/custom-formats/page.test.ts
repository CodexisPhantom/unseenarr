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

		expect((await screen.findByLabelText('Name') as HTMLInputElement).value).toBe('x265');
		expect((screen.getByLabelText('Condition name') as HTMLInputElement).value).toBe('HEVC');
		expect((screen.getByLabelText('Regular expression') as HTMLInputElement).value).toBe('hevc');
	});
});

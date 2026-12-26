// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import ProfileFormDialog from '#lib/components/profile-form-dialog.svelte';
import type { CustomFormat } from '#lib/custom-formats.js';
import type { QualityProfile } from '#lib/profiles.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { POST: vi.fn(), PATCH: vi.fn() }
}));

const hdr = { id: 1, name: 'HDR', mediaKind: 'movie' } as CustomFormat;
const dv = { id: 3, name: 'DV', mediaKind: 'movie' } as CustomFormat;
const x265 = { id: 2, name: 'x265', mediaKind: 'show' } as CustomFormat;

const profile = {
	id: 1,
	name: 'HD',
	mediaKind: 'movie',
	upgradeAllowed: true,
	cutoff: 7,
	items: [{ type: 'quality', qualityId: 7, allowed: true }],
	minFormatScore: 0,
	cutoffFormatScore: 0,
	minUpgradeFormatScore: 1,
	language: 'any',
	protocolPreference: null,
	formatScores: [{ customFormatId: 1, name: 'HDR', score: 300 }]
} as QualityProfile;

beforeEach(async () => {
	await setup();
});

afterEach(() => {
	cleanup();
	vi.clearAllMocks();
});

describe('profile form dialog formats', () => {
	it('keeps a new profile draft and typed scores when formats change', async () => {
		const view = render(
			ProfileFormDialog,
			{ props: { open: true, profile: null, formats: [hdr] } },
			{ wrapper: QueryWrapper }
		);
		const name = (await screen.findByLabelText('Name')) as HTMLInputElement;
		await fireEvent.input(name, { target: { value: 'My Profile' } });
		const score = (await screen.findByLabelText('HDR')) as HTMLInputElement;
		await fireEvent.input(score, { target: { value: '250' } });

		await view.rerender({
			open: true,
			profile: null,
			formats: [hdr, dv, x265]
		});

		expect((screen.getByLabelText('Name') as HTMLInputElement).value).toBe('My Profile');
		expect(await screen.findByLabelText('DV')).toBeTruthy();
		expect(screen.queryByLabelText('x265')).toBeNull();
		expect((screen.getByLabelText('HDR') as HTMLInputElement).value).toBe('250');
	});

	it('keeps an edited profile draft and its scores when formats change', async () => {
		const view = render(
			ProfileFormDialog,
			{ props: { open: true, profile, formats: [hdr] } },
			{ wrapper: QueryWrapper }
		);
		const name = (await screen.findByLabelText('Name')) as HTMLInputElement;
		await fireEvent.input(name, { target: { value: 'HD Renamed' } });

		await view.rerender({
			open: true,
			profile,
			formats: [hdr, dv, x265]
		});

		expect((screen.getByLabelText('Name') as HTMLInputElement).value).toBe('HD Renamed');
		expect((screen.getByLabelText('HDR') as HTMLInputElement).value).toBe('300');
		expect(screen.queryByLabelText('DV')).toBeNull();
		expect(screen.queryByLabelText('x265')).toBeNull();
	});

	it('resets the draft when the edited profile changes or the dialog reopens', async () => {
		const view = render(
			ProfileFormDialog,
			{ props: { open: true, profile, formats: [hdr] } },
			{ wrapper: QueryWrapper }
		);
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Temp' } });

		const other = {
			...profile,
			id: 2,
			name: 'Other',
			formatScores: [{ customFormatId: 1, name: 'HDR', score: -100 }]
		} as QualityProfile;
		await view.rerender({ open: true, profile: other, formats: [hdr] });
		expect((screen.getByLabelText('Name') as HTMLInputElement).value).toBe('Other');
		expect((screen.getByLabelText('HDR') as HTMLInputElement).value).toBe('-100');

		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Temp 2' } });
		await view.rerender({ open: false, profile: other, formats: [hdr] });
		await view.rerender({ open: true, profile: other, formats: [hdr] });
		expect(((await screen.findByLabelText('Name')) as HTMLInputElement).value).toBe('Other');
	});
});

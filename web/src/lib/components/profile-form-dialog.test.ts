// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import ProfileFormDialog from '#lib/components/profile-form-dialog.svelte';
import type { CustomFormat } from '#lib/custom-formats.js';
import type { QualityProfile } from '#lib/profiles.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { POST: vi.fn(), PATCH: vi.fn() }
}));

const post = vi.mocked(api.POST);
const patch = vi.mocked(api.PATCH);

const hdr = { id: 1, name: 'HDR', mediaKind: 'movie' } as CustomFormat;
const dv = { id: 3, name: 'DV', mediaKind: 'movie' } as CustomFormat;
const x265 = { id: 2, name: 'x265', mediaKind: 'show' } as CustomFormat;
const movieFormats = [
	hdr,
	dv,
	{ id: 4, name: 'REMUX', mediaKind: 'movie' },
	{ id: 5, name: 'ATMOS', mediaKind: 'movie' },
	{ id: 6, name: '10bit', mediaKind: 'movie' },
	{ id: 7, name: 'Subtitles', mediaKind: 'movie' }
] as CustomFormat[];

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

async function chooseKind(label: string) {
	const trigger = screen.getByRole('combobox', { name: 'For' });
	await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
	const option = await screen.findByRole('option', { name: label });
	await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
	await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
}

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
		expect((screen.getByLabelText('DV') as HTMLInputElement).value).toBe('0');
		expect(screen.queryByLabelText('x265')).toBeNull();
		expect((screen.getByLabelText('HDR') as HTMLInputElement).value).toBe('250');
	});

	it('drops a removed format and keeps the remaining scores', async () => {
		const view = render(
			ProfileFormDialog,
			{ props: { open: true, profile: null, formats: [hdr, dv] } },
			{ wrapper: QueryWrapper }
		);
		await fireEvent.input(await screen.findByLabelText('HDR'), { target: { value: '250' } });
		await fireEvent.input(screen.getByLabelText('DV'), { target: { value: '-100' } });

		await view.rerender({ open: true, profile: null, formats: [hdr] });

		expect((screen.getByLabelText('HDR') as HTMLInputElement).value).toBe('250');
		expect(screen.queryByLabelText('DV')).toBeNull();
	});

	it('keeps show scores when formats change while the kind is show', async () => {
		const view = render(
			ProfileFormDialog,
			{ props: { open: true, profile: null, formats: [hdr, x265] } },
			{ wrapper: QueryWrapper }
		);
		await chooseKind('TV shows');
		await fireEvent.input(await screen.findByLabelText('x265'), { target: { value: '700' } });
		const hevc = { id: 8, name: 'HEVC', mediaKind: 'show' } as CustomFormat;

		await view.rerender({ open: true, profile: null, formats: [hdr, dv, x265, hevc] });

		expect((screen.getByLabelText('x265') as HTMLInputElement).value).toBe('700');
		expect((await screen.findByLabelText('HEVC') as HTMLInputElement).value).toBe('0');
		expect(screen.queryByLabelText('HDR')).toBeNull();
		expect(screen.queryByLabelText('DV')).toBeNull();
	});

	it('clears the format filter when the kind changes', async () => {
		render(
			ProfileFormDialog,
			{ props: { open: true, profile: null, formats: [...movieFormats, x265] } },
			{ wrapper: QueryWrapper }
		);
		const filter = (await screen.findByLabelText('Filter custom formats')) as HTMLInputElement;
		await fireEvent.input(filter, { target: { value: 'HDR' } });
		expect(screen.queryByLabelText('DV')).toBeNull();

		await chooseKind('TV shows');

		expect(await screen.findByLabelText('x265')).toBeTruthy();
		expect(screen.queryByLabelText('Filter custom formats')).toBeNull();
		expect(screen.queryByText(/No custom formats match/)).toBeNull();

		await chooseKind('Movies');

		const movieFilter = screen.getByLabelText('Filter custom formats') as HTMLInputElement;
		expect(movieFilter.value).toBe('');
		expect(screen.getByLabelText('DV')).toBeTruthy();
	});

	it('keeps a modified score on an edited profile when formats change', async () => {
		const view = render(
			ProfileFormDialog,
			{ props: { open: true, profile, formats: [hdr] } },
			{ wrapper: QueryWrapper }
		);
		await fireEvent.input(await screen.findByLabelText('HDR'), { target: { value: '450' } });

		await view.rerender({ open: true, profile, formats: [hdr, dv, x265] });

		expect((screen.getByLabelText('HDR') as HTMLInputElement).value).toBe('450');
		expect(screen.queryByLabelText('DV')).toBeNull();
		expect(screen.queryByLabelText('x265')).toBeNull();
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
		await fireEvent.input(screen.getByLabelText('HDR'), { target: { value: '999' } });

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
		await fireEvent.input(screen.getByLabelText('HDR'), { target: { value: '123' } });
		await view.rerender({ open: false, profile: other, formats: [hdr] });
		await view.rerender({ open: true, profile: other, formats: [hdr] });
		expect(((await screen.findByLabelText('Name')) as HTMLInputElement).value).toBe('Other');
		expect(((await screen.findByLabelText('HDR')) as HTMLInputElement).value).toBe('-100');
	});

	it('switches between a new profile and an existing profile while open', async () => {
		const view = render(
			ProfileFormDialog,
			{ props: { open: true, profile: null, formats: [hdr, x265] } },
			{ wrapper: QueryWrapper }
		);
		await fireEvent.input(await screen.findByLabelText('Name'), { target: { value: 'Draft' } });
		await fireEvent.input(screen.getByLabelText('HDR'), { target: { value: '100' } });

		await view.rerender({ open: true, profile, formats: [hdr, x265] });
		expect((screen.getByLabelText('Name') as HTMLInputElement).value).toBe('HD');
		expect((screen.getByLabelText('HDR') as HTMLInputElement).value).toBe('300');
		expect(screen.queryByLabelText('x265')).toBeNull();

		await fireEvent.input(screen.getByLabelText('HDR'), { target: { value: '50' } });
		await view.rerender({ open: true, profile: null, formats: [hdr, x265] });
		expect((screen.getByLabelText('Name') as HTMLInputElement).value).toBe('');
		expect((screen.getByLabelText('HDR') as HTMLInputElement).value).toBe('0');
		expect(screen.queryByLabelText('x265')).toBeNull();
	});

	it('resets typed scores when the dialog closes and reopens', async () => {
		const view = render(
			ProfileFormDialog,
			{ props: { open: true, profile: null, formats: [hdr] } },
			{ wrapper: QueryWrapper }
		);
		await fireEvent.input(await screen.findByLabelText('Name'), { target: { value: 'Draft' } });
		await fireEvent.input(await screen.findByLabelText('HDR'), { target: { value: '250' } });

		await view.rerender({ open: false, profile: null, formats: [hdr] });
		await view.rerender({ open: true, profile: null, formats: [hdr] });

		expect(((await screen.findByLabelText('Name')) as HTMLInputElement).value).toBe('');
		expect(((await screen.findByLabelText('HDR')) as HTMLInputElement).value).toBe('0');
	});

	it('shows shared sizes and saves an override when one is edited', async () => {
		patch.mockResolvedValue({ data: { id: profile.id }, error: undefined } as never);
		const editable = {
			...profile,
			items: [{ type: 'quality', qualityId: 7, allowed: true }],
			qualitySizes: []
		} as QualityProfile;
		render(
			ProfileFormDialog,
			{
				props: {
					open: true,
					profile: editable,
					formats: [hdr],
					qualityDefinitions: {
						movie: [
							{
								mediaKind: 'movie',
								qualityId: 7,
								name: 'Bluray-1080p',
								title: 'Bluray-1080p',
								minSize: 0,
								preferredSize: 95,
								maxSize: 130
							}
						],
						show: []
					}
				}
			},
			{ wrapper: QueryWrapper }
		);
		expect(await screen.findByText('Shared')).toBeTruthy();
		await fireEvent.input(screen.getByLabelText('Minimum size of Bluray-1080p'), {
			target: { value: '5' }
		});
		await vi.waitFor(() => expect(screen.getByText('Profile')).toBeTruthy());

		const form = document.querySelector('form');
		if (!form) throw new Error('The profile form did not render.');
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/quality-profiles/{id}', {
				params: { path: { id: profile.id } },
				body: expect.objectContaining({
					qualitySizes: [
						{
							qualityId: 7,
							minSize: 5,
							preferredSize: 95,
							maxSize: 130
						}
					]
				})
			})
		);
		await vi.waitFor(() => expect(screen.queryByLabelText('Name')).toBeNull());
	});

	it('resets a profile size back to the shared one', async () => {
		patch.mockResolvedValue({ data: { id: profile.id }, error: undefined } as never);
		const editable = {
			...profile,
			items: [{ type: 'quality', qualityId: 7, allowed: true }],
			qualitySizes: [{ qualityId: 7, minSize: 5, preferredSize: 95, maxSize: 130 }]
		} as QualityProfile;
		render(
			ProfileFormDialog,
			{
				props: {
					open: true,
					profile: editable,
					formats: [hdr],
					qualityDefinitions: {
						movie: [
							{
								mediaKind: 'movie',
								qualityId: 7,
								name: 'Bluray-1080p',
								title: 'Bluray-1080p',
								minSize: 0,
								preferredSize: 95,
								maxSize: 130
							}
						],
						show: []
					}
				}
			},
			{ wrapper: QueryWrapper }
		);
		expect(await screen.findByText('Profile')).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: 'Use shared' }));
		expect(await screen.findByText('Shared')).toBeTruthy();

		const form = document.querySelector('form');
		if (!form) throw new Error('The profile form did not render.');
		await fireEvent.submit(form);
		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/quality-profiles/{id}', {
				params: { path: { id: profile.id } },
				body: expect.objectContaining({ qualitySizes: [] })
			})
		);
		await vi.waitFor(() => expect(screen.queryByLabelText('Name')).toBeNull());
	});

	it('posts the chosen kind and entered scores when creating a profile', async () => {
		post.mockResolvedValue({ data: { id: 9 }, error: undefined } as never);
		render(
			ProfileFormDialog,
			{ props: { open: true, profile: null, formats: [hdr, x265] } },
			{ wrapper: QueryWrapper }
		);
		await screen.findByLabelText('HDR');
		await chooseKind('TV shows');
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Shows' } });
		await fireEvent.input(await screen.findByLabelText('x265'), { target: { value: '500' } });

		const form = document.querySelector('form');
		if (!form) throw new Error('The profile form did not render.');
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/quality-profiles', {
				body: expect.objectContaining({
					name: 'Shows',
					mediaKind: 'show',
					formatScores: [{ customFormatId: x265.id, score: 500 }]
				})
			})
		);
	});
});

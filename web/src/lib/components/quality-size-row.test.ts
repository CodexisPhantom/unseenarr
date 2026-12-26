// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { tick } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import QualitySizeRow from '#lib/components/quality-size-row.svelte';
import type { QualityDefinition } from '#lib/quality-definitions.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { PATCH: vi.fn() }
}));

const patch = vi.mocked(api.PATCH);

const definition: QualityDefinition = {
	mediaKind: 'movie',
	qualityId: 5,
	name: 'WEBDL-720p',
	title: 'WEBDL-720p',
	minSize: 0,
	preferredSize: 95,
	maxSize: 100
};

let warnings: unknown[][];

beforeEach(async () => {
	warnings = [];
	vi.spyOn(console, 'warn').mockImplementation((...args) => {
		warnings.push(args);
	});
	await setup();
});

afterEach(async () => {
	cleanup();
	await tick();
	const logged = warnings.flat().map(String).join('\n');
	vi.restoreAllMocks();
	vi.clearAllMocks();
	expect(logged).not.toContain('binding_property_non_reactive');
});

async function renderRow(value: QualityDefinition = definition) {
	const view = render(
		QualitySizeRow,
		{ props: { definition: value, manage: true } },
		{ wrapper: QueryWrapper }
	);
	await screen.findByLabelText(`Minimum of ${value.name}`);
	await tick();
	return view;
}

function validationProblem(field: string, message: string) {
	return {
		error: {
			type: 'https://unseenarr.invalid/problems/validation',
			title: 'Validation failed',
			status: 422,
			code: 'validation',
			detail: 'Validation failed',
			errors: [{ field, message }]
		}
	} as never;
}

describe('quality-size-row', () => {
	it('enables Save when a limit changes and sends the changed limit', async () => {
		patch.mockResolvedValue({ data: { ...definition, maxSize: 120 } } as never);
		await renderRow();
		const save = screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement;
		expect(save.disabled).toBe(true);

		await fireEvent.input(screen.getByLabelText('Maximum of WEBDL-720p'), {
			target: { value: '120' }
		});

		expect(save.disabled).toBe(false);
		await fireEvent.click(save);

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/quality-definitions/{qualityId}', {
				params: { path: { qualityId: 5 } },
				body: { maxSize: 120 }
			})
		);
	});

	it('resets the draft when the stored definition changes after a save', async () => {
		const saved = { ...definition, maxSize: 130 };
		patch.mockResolvedValue({ data: saved } as never);
		const view = await renderRow();
		const maximum = screen.getByLabelText('Maximum of WEBDL-720p') as HTMLInputElement;
		await fireEvent.input(maximum, { target: { value: '120' } });
		const save = screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement;
		expect(save.disabled).toBe(false);

		await fireEvent.click(save);
		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/quality-definitions/{qualityId}', {
				params: { path: { qualityId: 5 } },
				body: { maxSize: 120 }
			})
		);

		await view.rerender({ definition: saved, manage: true });
		await vi.waitFor(() => expect(maximum.value).toBe('130'));
		expect(save.disabled).toBe(true);
	});

	it('adopts new stored values when the draft is clean', async () => {
		const view = await renderRow();
		const maximum = screen.getByLabelText('Maximum of WEBDL-720p') as HTMLInputElement;
		const save = screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement;

		await view.rerender({ definition: { ...definition, maxSize: 130 }, manage: true });
		await vi.waitFor(() => expect(maximum.value).toBe('130'));
		expect(save.disabled).toBe(true);
	});

	it('keeps unsaved edits when the definition refetches', async () => {
		const view = await renderRow();
		const maximum = screen.getByLabelText('Maximum of WEBDL-720p') as HTMLInputElement;
		await fireEvent.input(maximum, { target: { value: '120' } });
		const save = screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement;
		expect(save.disabled).toBe(false);

		await view.rerender({ definition: { ...definition, preferredSize: 90 }, manage: true });
		await tick();

		expect(maximum.value).toBe('120');
		expect(save.disabled).toBe(false);
	});

	it('keeps edits made while a save is in flight', async () => {
		let resolvePatch!: (value: unknown) => void;
		patch.mockImplementation(
			() =>
				new Promise((resolve) => {
					resolvePatch = resolve;
				}) as never
		);
		const view = await renderRow();
		const maximum = screen.getByLabelText('Maximum of WEBDL-720p') as HTMLInputElement;
		const preferred = screen.getByLabelText('Preferred size of WEBDL-720p') as HTMLInputElement;
		await fireEvent.input(maximum, { target: { value: '120' } });
		const save = screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement;
		await fireEvent.click(save);
		await vi.waitFor(() => expect(patch).toHaveBeenCalled());

		await fireEvent.input(preferred, { target: { value: '110' } });
		resolvePatch({ data: { ...definition, maxSize: 120 } });
		await vi.waitFor(() => expect(save.disabled).toBe(false));

		await view.rerender({ definition: { ...definition, maxSize: 120 }, manage: true });
		await tick();

		expect(maximum.value).toBe('120');
		expect(preferred.value).toBe('110');
	});

	it('sends null when an optional limit is cleared', async () => {
		patch.mockResolvedValue({ data: { ...definition, preferredSize: null } } as never);
		await renderRow();

		await fireEvent.input(screen.getByLabelText('Preferred size of WEBDL-720p'), {
			target: { value: '' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/quality-definitions/{qualityId}', {
				params: { path: { qualityId: 5 } },
				body: { preferredSize: null }
			})
		);
	});

	it('shows the problem when only the minimum is cleared', async () => {
		await renderRow();

		const minimum = screen.getByLabelText('Minimum of WEBDL-720p') as HTMLInputElement;
		await fireEvent.input(minimum, { target: { value: '' } });

		expect(minimum.value).toBe('');
		expect((screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement).disabled).toBe(
			true
		);
		expect((await screen.findByRole('alert')).textContent).toContain('minimum');
	});

	it('changes the minimum and empties the maximum', async () => {
		patch.mockResolvedValue({ data: { ...definition, minSize: 10, maxSize: null } } as never);
		await renderRow();

		const minimum = screen.getByLabelText('Minimum of WEBDL-720p') as HTMLInputElement;
		const maximum = screen.getByLabelText('Maximum of WEBDL-720p') as HTMLInputElement;
		await fireEvent.input(minimum, { target: { value: '10' } });
		await fireEvent.input(maximum, { target: { value: '' } });
		expect(minimum.value).toBe('10');
		expect(maximum.value).toBe('');
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/quality-definitions/{qualityId}', {
				params: { path: { qualityId: 5 } },
				body: { minSize: 10, maxSize: null }
			})
		);
	});

	it('clears a save error after a successful save', async () => {
		patch
			.mockResolvedValueOnce(validationProblem('maxSize', 'must be more than 0'))
			.mockResolvedValueOnce({ data: { ...definition, maxSize: 120 } } as never);
		await renderRow();
		const maximum = screen.getByLabelText('Maximum of WEBDL-720p') as HTMLInputElement;
		await fireEvent.input(maximum, { target: { value: '120' } });
		const save = screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement;
		await fireEvent.click(save);
		expect(await screen.findByText('must be more than 0')).toBeTruthy();

		await fireEvent.click(save);
		await vi.waitFor(() => expect(patch).toHaveBeenCalledTimes(2));
		await vi.waitFor(() => expect(screen.queryByText('must be more than 0')).toBeNull());
	});

	it('clears a save error when the definition refetches over a clean draft', async () => {
		patch.mockResolvedValueOnce(validationProblem('maxSize', 'must be more than 0'));
		const view = await renderRow();
		const maximum = screen.getByLabelText('Maximum of WEBDL-720p') as HTMLInputElement;
		await fireEvent.input(maximum, { target: { value: '120' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));
		expect(await screen.findByText('must be more than 0')).toBeTruthy();

		await fireEvent.input(maximum, { target: { value: '100' } });
		await view.rerender({ definition: { ...definition, maxSize: 130 }, manage: true });
		await vi.waitFor(() => expect(maximum.value).toBe('130'));
		expect(screen.queryByText('must be more than 0')).toBeNull();
	});

	it('uses the media kind path for a TV definition', async () => {
		const showDefinition: QualityDefinition = {
			...definition,
			mediaKind: 'show',
			qualityId: 7,
			name: 'WEBDL-1080p',
			title: 'WEBDL-1080p'
		};
		patch.mockResolvedValue({ data: { ...showDefinition, preferredSize: 110 } } as never);
		await renderRow(showDefinition);

		await fireEvent.input(screen.getByLabelText('Preferred size of WEBDL-1080p'), {
			target: { value: '110' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/quality-definitions/{mediaKind}/{qualityId}', {
				params: { path: { mediaKind: 'show', qualityId: 7 } },
				body: { preferredSize: 110 }
			})
		);
	});
});

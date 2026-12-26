// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { tick } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import CustomFormatFormDialog from '#lib/components/custom-format-form-dialog.svelte';
import type { CustomFormat } from '#lib/custom-formats.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { POST: vi.fn(), PATCH: vi.fn() }
}));

const post = vi.mocked(api.POST);
const patch = vi.mocked(api.PATCH);

const existing: CustomFormat = {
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

function validationProblem(errors: Array<{ field: string; message: string }>) {
	return {
		data: undefined,
		error: {
			type: 'https://unseenarr.invalid/problems/validation',
			title: 'Validation failed',
			status: 422,
			code: 'validation',
			detail: 'Validation failed',
			errors
		}
	} as never;
}

async function renderDialog(format: CustomFormat | null) {
	const view = render(
		CustomFormatFormDialog,
		{ props: { open: true, format } },
		{ wrapper: QueryWrapper }
	);
	await screen.findByLabelText('Name');
	const form = document.querySelector('form');
	if (!form) throw new Error('The custom format form did not render.');
	return { view, form };
}

describe('custom-format-form-dialog', () => {
	it('creates a format with its specifications', async () => {
		post.mockResolvedValue({ data: { ...existing, id: 4, name: 'HEVC' } } as never);
		const { form } = await renderDialog(null);

		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'HEVC' } });
		await fireEvent.click(
			screen.getByRole('switch', { name: 'Include custom format when renaming' })
		);
		await fireEvent.click(screen.getByRole('button', { name: 'Add condition' }));

		const conditionNames = screen.getAllByLabelText('Condition name');
		const expressions = screen.getAllByLabelText('Regular expression');
		expect(conditionNames).toHaveLength(2);
		expect(expressions).toHaveLength(2);

		await fireEvent.input(conditionNames[0], { target: { value: 'HEVC' } });
		await fireEvent.input(expressions[0], { target: { value: 'hevc' } });
		await fireEvent.click(screen.getAllByRole('switch', { name: 'Required' })[0]);
		await fireEvent.input(conditionNames[1], { target: { value: 'Not x265' } });
		await fireEvent.input(expressions[1], { target: { value: 'x265' } });
		await fireEvent.click(screen.getAllByRole('switch', { name: 'Negate' })[1]);

		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/custom-formats', {
				body: {
					name: 'HEVC',
					mediaKind: 'movie',
					includeCustomFormatWhenRenaming: true,
					specifications: [
						{
							name: 'HEVC',
							implementation: 'ReleaseTitleSpecification',
							negate: false,
							required: true,
							fields: [{ name: 'value', value: 'hevc' }]
						},
						{
							name: 'Not x265',
							implementation: 'ReleaseTitleSpecification',
							negate: true,
							required: false,
							fields: [{ name: 'value', value: 'x265' }]
						}
					]
				}
			})
		);
	});

	it('saves changes to an existing format', async () => {
		patch.mockResolvedValue({ data: { ...existing, name: 'Updated' } } as never);
		const { form } = await renderDialog(existing);

		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Updated' } });
		await fireEvent.input(screen.getByLabelText('Regular expression'), {
			target: { value: 'x265' }
		});
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/custom-formats/{id}', {
				params: { path: { id: 3 } },
				body: {
					name: 'Updated',
					includeCustomFormatWhenRenaming: true,
					specifications: [
						{
							name: 'HEVC',
							implementation: 'ReleaseTitleSpecification',
							negate: false,
							required: true,
							fields: [{ name: 'value', value: 'x265' }]
						}
					]
				}
			})
		);
	});

	it('resets the form after a save and when the dialog reopens', async () => {
		post.mockResolvedValue({ data: { ...existing, id: 4, name: 'Created' } } as never);
		const { view, form } = await renderDialog(null);

		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Created' } });
		await fireEvent.input(screen.getByLabelText('Condition name'), {
			target: { value: 'HEVC' }
		});
		await fireEvent.submit(form);
		await vi.waitFor(() => expect(post).toHaveBeenCalled());
		await vi.waitFor(() => expect(screen.queryByLabelText('Name')).toBeNull());

		await view.rerender({ open: false, format: null });
		await view.rerender({ open: true, format: null });
		await screen.findByLabelText('Name');
		expect((screen.getByLabelText('Name') as HTMLInputElement).value).toBe('');
		expect((screen.getByLabelText('Condition name') as HTMLInputElement).value).toBe('');

		await view.rerender({ open: false, format: null });
		await view.rerender({ open: true, format: existing });
		await screen.findByLabelText('Name');
		expect((screen.getByLabelText('Name') as HTMLInputElement).value).toBe('x265');
		expect((screen.getByLabelText('Condition name') as HTMLInputElement).value).toBe('HEVC');
		expect((screen.getByLabelText('Regular expression') as HTMLInputElement).value).toBe('hevc');

		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Unsaved' } });
		await view.rerender({ open: false, format: existing });
		await view.rerender({ open: true, format: existing });
		await screen.findByLabelText('Name');
		expect((screen.getByLabelText('Name') as HTMLInputElement).value).toBe('x265');
	});

	it('resets switches and condition values after a save and on reopen', async () => {
		patch.mockResolvedValue({
			data: { ...existing, includeCustomFormatWhenRenaming: false }
		} as never);
		const { view, form } = await renderDialog(existing);
		const rename = () =>
			screen.getByRole('switch', { name: 'Include custom format when renaming' });
		const negate = () => screen.getByRole('switch', { name: 'Negate' });
		const required = () => screen.getByRole('switch', { name: 'Required' });

		expect(rename().getAttribute('aria-checked')).toBe('true');
		expect(negate().getAttribute('aria-checked')).toBe('false');
		expect(required().getAttribute('aria-checked')).toBe('true');

		await fireEvent.click(rename());
		await fireEvent.click(negate());
		await fireEvent.click(required());
		await fireEvent.input(screen.getByLabelText('Regular expression'), {
			target: { value: 'x265' }
		});

		expect(rename().getAttribute('aria-checked')).toBe('false');
		expect(negate().getAttribute('aria-checked')).toBe('true');
		expect(required().getAttribute('aria-checked')).toBe('false');

		await fireEvent.submit(form);
		await vi.waitFor(() => expect(patch).toHaveBeenCalled());
		await vi.waitFor(() => expect(screen.queryByLabelText('Name')).toBeNull());

		await view.rerender({ open: false, format: existing });
		await view.rerender({ open: true, format: existing });
		await screen.findByLabelText('Name');

		expect(rename().getAttribute('aria-checked')).toBe('true');
		expect(negate().getAttribute('aria-checked')).toBe('false');
		expect(required().getAttribute('aria-checked')).toBe('true');
		expect((screen.getByLabelText('Regular expression') as HTMLInputElement).value).toBe('hevc');
	});

	it('keeps an emptied range limit empty and blocks Save with a message', async () => {
		const sizeFormat: CustomFormat = {
			...existing,
			name: 'Size',
			specifications: [
				{
					name: '',
					implementation: 'SizeSpecification',
					negate: false,
					required: false,
					fields: [
						{ name: 'min', value: 0 as never },
						{ name: 'max', value: 50 as never }
					]
				}
			]
		};
		patch.mockResolvedValue({ data: sizeFormat } as never);
		const { form } = await renderDialog(sizeFormat);
		const minimum = screen.getByLabelText('Minimum (GiB)') as HTMLInputElement;
		const maximum = screen.getByLabelText('Maximum (GiB)') as HTMLInputElement;
		const save = screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement;
		expect(minimum.value).toBe('0');
		expect(maximum.value).toBe('50');
		expect(save.disabled).toBe(false);

		await fireEvent.input(minimum, { target: { value: '10' } });
		await fireEvent.input(maximum, { target: { value: '60' } });
		expect(minimum.value).toBe('10');
		expect(maximum.value).toBe('60');

		await fireEvent.input(minimum, { target: { value: '' } });
		expect(minimum.value).toBe('');
		expect(save.disabled).toBe(true);
		expect((await screen.findByRole('alert')).textContent).toContain('Size');
		await fireEvent.submit(form);
		expect(patch).not.toHaveBeenCalled();

		await fireEvent.input(minimum, { target: { value: '10' } });
		await fireEvent.input(maximum, { target: { value: '' } });
		expect(maximum.value).toBe('');
		expect(save.disabled).toBe(true);
		expect((await screen.findByRole('alert')).textContent).toContain('Size');

		await fireEvent.input(maximum, { target: { value: '60' } });
		expect(save.disabled).toBe(false);
		await fireEvent.submit(form);
		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/custom-formats/{id}', {
				params: { path: { id: 3 } },
				body: expect.objectContaining({
					specifications: [
						expect.objectContaining({
							fields: [
								{ name: 'min', value: 10 },
								{ name: 'max', value: 60 }
							]
						})
					]
				})
			})
		);
	});

	it('clears save errors after a successful save and on reopen', async () => {
		patch
			.mockResolvedValueOnce(
				validationProblem([
					{ field: 'name', message: 'must be unique' },
					{ field: 'specifications[0].fields.value', message: 'must be a valid regex' },
					{ field: 'bogus', message: 'nope' }
				])
			)
			.mockResolvedValueOnce({ data: existing } as never);
		const { view, form } = await renderDialog(existing);
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Taken' } });
		await fireEvent.submit(form);

		expect(await screen.findByText('must be unique')).toBeTruthy();
		expect(await screen.findByText('must be a valid regex')).toBeTruthy();
		expect(await screen.findByText('bogus: nope')).toBeTruthy();

		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'x265' } });
		await fireEvent.submit(form);
		await vi.waitFor(() => expect(patch).toHaveBeenCalledTimes(2));
		await vi.waitFor(() => expect(screen.queryByLabelText('Name')).toBeNull());

		await view.rerender({ open: false, format: existing });
		await view.rerender({ open: true, format: existing });
		await screen.findByLabelText('Name');

		expect(screen.queryByText('must be unique')).toBeNull();
		expect(screen.queryByText('must be a valid regex')).toBeNull();
		expect(screen.queryByText('bogus: nope')).toBeNull();
	});
});

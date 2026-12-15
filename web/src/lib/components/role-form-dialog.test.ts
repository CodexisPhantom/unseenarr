// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import RoleFormDialog from '#lib/components/role-form-dialog.svelte';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { POST: vi.fn(), PATCH: vi.fn() }
}));

const post = vi.mocked(api.POST);

afterEach(cleanup);
beforeEach(async () => {
	await setup();
	vi.clearAllMocks();
});

function problemWith(errors: Array<{ field: string; message: string }>) {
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
	};
}

async function renderDialog() {
	const view = render(
		RoleFormDialog,
		{ props: { open: true, role: null, catalog: [] } },
		{ wrapper: QueryWrapper }
	);
	void view;
	// Dialog content portals to <body>, outside the render container.
	await screen.findByLabelText('Name');
	const form = document.querySelector('form');
	if (!form) throw new Error('The dialog form did not render.');
	return form;
}

describe('role-form-dialog', () => {
	it('refuses a blank name with a client message and never calls the API', async () => {
		const form = await renderDialog();
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: '   ' } });
		await fireEvent.submit(form);
		expect(screen.getByText('Enter a name')).toBeTruthy();
		expect(post).not.toHaveBeenCalled();
	});

	it('shows a server field error under the field it names', async () => {
		post.mockResolvedValue(problemWith([{ field: 'name', message: 'must not be empty' }]) as never);
		const form = await renderDialog();
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Editors' } });
		await fireEvent.submit(form);
		expect(await screen.findByText('must not be empty')).toBeTruthy();
		// The dialog stays open so the value can be fixed.
		expect(screen.getByRole('button', { name: 'Save' })).toBeTruthy();
	});

	it('keeps an error for a field the form does not render as one form line', async () => {
		post.mockResolvedValue(problemWith([{ field: 'bogus', message: 'nope' }]) as never);
		const form = await renderDialog();
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'Editors' } });
		await fireEvent.submit(form);
		expect(await screen.findByText('bogus: nope')).toBeTruthy();
	});
});

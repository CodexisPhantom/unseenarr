// @vitest-environment jsdom
import { cleanup, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vite-plus/test';
import FieldError from '#lib/components/field-error.svelte';
import FieldErrorTestFixture from '#lib/components/field-error-test-fixture.svelte';

afterEach(cleanup);

describe('FieldError', () => {
	it('announces the message and associates it with its control', async () => {
		render(FieldErrorTestFixture);
		const message = screen.getByRole('alert');
		const input = screen.getByRole('textbox', { name: 'Name' });
		expect(message.textContent).toBe('must not be empty');
		expect(input.getAttribute('aria-invalid')).toBe('true');
		expect(input.getAttribute('aria-describedby')).toBe(message.id);
	});

	it('renders nothing without a message', () => {
		const { container } = render(FieldError, { props: { message: '' } });
		expect(container.textContent).toBe('');
	});
});

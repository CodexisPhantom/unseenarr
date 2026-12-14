// @vitest-environment jsdom
import { cleanup, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it } from 'vitest';
import FieldError from '#lib/components/field-error.svelte';

afterEach(cleanup);

describe('FieldError', () => {
	it('shows the message for its field', () => {
		render(FieldError, { props: { message: 'must not be empty' } });
		expect(screen.getByText('must not be empty')).toBeTruthy();
	});

	it('renders nothing without a message', () => {
		const { container } = render(FieldError, { props: { message: '' } });
		expect(container.textContent).toBe('');
	});
});

import { describe, expect, it } from 'vite-plus/test';
import { z } from 'zod';
import {
	applyError,
	applyProblem,
	fieldErrorsFromIssues,
	problemError,
	problemFromError,
	type Problem
} from './problem-errors.js';

function problem(overrides: Partial<Problem> = {}): Problem {
	return {
		type: 'https://unseenarr.invalid/problems/validation',
		title: 'Validation failed',
		status: 422,
		code: 'validation',
		detail: 'name must not be empty',
		errors: [{ field: 'name', message: 'must not be empty' }],
		...overrides
	};
}

describe('applyProblem', () => {
	it('puts a known field error next to its field and keeps the form line empty', () => {
		expect(applyProblem(problem(), { fields: ['name', 'url'] })).toEqual({
			fields: { name: 'must not be empty' },
			formError: ''
		});
	});

	it('joins repeated messages for one field', () => {
		const value = problem({
			errors: [
				{ field: 'name', message: 'must not be empty' },
				{ field: 'name', message: 'must be at most 64 characters' }
			]
		});
		expect(applyProblem(value, { fields: ['name'] }).fields).toEqual({
			name: 'must not be empty must be at most 64 characters'
		});
	});

	it('keeps an error with no rendered field as a form line instead of dropping it', () => {
		const value = problem({
			errors: [
				{ field: 'name', message: 'must not be empty' },
				{ field: 'remotePath', message: 'and localPath must be set together' }
			]
		});
		expect(applyProblem(value, { fields: ['name', 'url'] })).toEqual({
			fields: { name: 'must not be empty' },
			formError: 'remotePath: and localPath must be set together'
		});
	});

	it('renames a server field onto the control that shows it', () => {
		const value = problem({
			errors: [{ field: 'qualityProfileIds', message: 'must hold at least one quality profile' }]
		});
		expect(
			applyProblem(value, { aliases: { qualityProfileIds: 'profileId' } }).fields
		).toEqual({ profileId: 'must hold at least one quality profile' });
	});

	it('maps indexed imported item errors to the JSON body field', () => {
		const value = problem({
			errors: [
				{ field: 'items[0]', message: 'must be an object' },
				{ field: 'items[1].name', message: 'must not be empty' }
			]
		});
		expect(
			applyProblem(value, { fields: ['body'], prefixes: { 'items[': 'body' } })
		).toEqual({
			fields: { body: 'must be an object must not be empty' },
			formError: ''
		});
	});

	it('lands indexed fields on the list editor that owns them', () => {
		const value = problem({
			errors: [
				{ field: 'specifications[2].fields.value', message: 'must be a valid regular expression' },
				{ field: 'items[0]', message: 'must be a language code such as `en`' }
			]
		});
		expect(
			applyProblem(value, {
				prefixes: { 'specifications[': 'specifications', 'items[': 'items' }
			})
		).toEqual({
			fields: {
				specifications: 'must be a valid regular expression',
				items: 'must be a language code such as `en`'
			},
			formError: ''
		});
	});

	it('falls back to the detail, then the title, then the given fallback', () => {
		expect(applyProblem(problem({ errors: [] }), { fields: ['name'] }).formError).toBe(
			'name must not be empty'
		);
		expect(
			applyProblem(problem({ errors: [], detail: null }), { fields: ['name'] }).formError
		).toBe('Validation failed');
		expect(
			applyProblem(problem({ errors: [], detail: null, title: ' ' }), {}, 'Save failed.').formError
		).toBe('Save failed.');
		expect(applyProblem(null, {}, 'Save failed.')).toEqual({
			fields: {},
			formError: 'Save failed.'
		});
		expect(applyProblem(undefined)).toEqual({ fields: {}, formError: 'Request failed.' });
	});

	it('ignores blank field messages', () => {
		const value = problem({
			detail: 'The save was refused.',
			errors: [{ field: 'name', message: '  ' }]
		});
		expect(applyProblem(value, { fields: ['name'] })).toEqual({
			fields: {},
			formError: 'The save was refused.'
		});
	});
});

describe('problemError and applyError', () => {
	it('keeps the problem on the thrown error so onError can map it', () => {
		const error = problemError(problem());
		expect(error.message).toBe('name must not be empty');
		expect(problemFromError(error)).toEqual(problem());
		expect(applyError(error, { fields: ['name'] })).toEqual({
			fields: { name: 'must not be empty' },
			formError: ''
		});
	});

	it('uses the fallback when the problem has neither detail nor title', () => {
		const error = problemError(problem({ detail: null, title: '', errors: [] }), 'Save failed.');
		expect(error.message).toBe('Save failed.');
	});

	it('shows a plain error as one form line', () => {
		expect(applyError(new Error('Choose a root folder.'))).toEqual({
			fields: {},
			formError: 'Choose a root folder.'
		});
		expect(problemFromError(new Error('nope'))).toBeNull();
		expect(problemFromError('nope')).toBeNull();
		expect(problemFromError(new Error('x', { cause: { title: 'T' } }))).toBeNull();
	});
});

describe('fieldErrorsFromIssues', () => {
	it('keys zod issues by their first path segment', () => {
		const schema = z.object({
			name: z.string().trim().min(1, 'Enter a name'),
			permissions: z.array(z.string()).min(1, 'Choose at least one permission')
		});
		const checked = schema.safeParse({ name: ' ', permissions: [] });
		expect(checked.success).toBe(false);
		if (!checked.success) {
			expect(fieldErrorsFromIssues(checked.error.issues)).toEqual({
				name: 'Enter a name',
				permissions: 'Choose at least one permission'
			});
		}
	});

	it('skips issues without a field and joins repeats', () => {
		expect(
			fieldErrorsFromIssues([
				{ path: [], message: 'Whole form' },
				{ path: ['name'], message: 'Must not be empty' },
				{ path: ['name', 0], message: '(too short)' }
			])
		).toEqual({ name: 'Must not be empty (too short)' });
	});
});

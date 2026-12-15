import { describe, expect, it } from 'vite-plus/test';
import { normalizeTagLabel, tagProblem } from './tags.js';

describe('normalizeTagLabel', () => {
	it('trims and lowers case like the server', () => {
		expect(normalizeTagLabel(' 4K-HDR ')).toBe('4k-hdr');
		expect(normalizeTagLabel('Movies')).toBe('movies');
	});
});

describe('tagProblem', () => {
	it('accepts the labels the server accepts', () => {
		for (const label of ['4k', '4k-hdr', 'a', '1080p', 'x'.repeat(64), 'ABC ']) {
			expect(tagProblem(label), label).toBe('');
		}
	});

	it('refuses an empty label', () => {
		expect(tagProblem('')).toBeTruthy();
		expect(tagProblem('   ')).toBeTruthy();
	});

	it('refuses a label over 64 characters', () => {
		expect(tagProblem('x'.repeat(65))).toBeTruthy();
	});

	it('refuses spaces, underscores and non-ASCII letters', () => {
		for (const label of ['has space', 'under_score', 'ünï', 'a/b', 'a.b']) {
			expect(tagProblem(label), label).toBeTruthy();
		}
	});
});

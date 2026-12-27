import { describe, expect, it } from 'vite-plus/test';
import { changeCountLabel, pathKindLabel, PATH_KIND_LABELS } from './organize.js';

describe('organize labels', () => {
	it('names every path kind', () => {
		expect(pathKindLabel('folder')).toBe('Folder');
		expect(pathKindLabel('video')).toBe('Video');
		expect(pathKindLabel('subtitle')).toBe('Subtitle');
		expect(pathKindLabel('sidecar')).toBe('Side file');
		expect(Object.keys(PATH_KIND_LABELS)).toHaveLength(4);
	});

	it('counts paths in words', () => {
		expect(changeCountLabel(0)).toBe('No paths will change.');
		expect(changeCountLabel(1)).toBe('1 path will change.');
		expect(changeCountLabel(3)).toBe('3 paths will change.');
	});
});

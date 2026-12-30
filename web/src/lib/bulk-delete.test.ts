import { describe, expect, it } from 'vite-plus/test';
import {
	bulkDeleteBody,
	bulkDeleteCheckboxLabel,
	bulkDeleteDescription,
	bulkDeleteHeading,
	bulkDeleteSummary
} from './bulk-delete.js';

describe('bulk delete copy and bodies', () => {
	it('builds a body for the selected ids and the delete files option', () => {
		expect(bulkDeleteBody([3, 4], true, true)).toEqual({
			ids: [3, 4],
			deleteFiles: true,
			addImportExclusion: true
		});
		expect(bulkDeleteBody([3], false, false)).toEqual({
			ids: [3],
			deleteFiles: false,
			addImportExclusion: false
		});
	});

	it('names the number of titles in the heading and checkbox', () => {
		expect(bulkDeleteHeading('movie', 1)).toBe('Delete 1 movie?');
		expect(bulkDeleteHeading('movie', 3)).toBe('Delete 3 movies?');
		expect(bulkDeleteHeading('show', 1)).toBe('Delete 1 show?');
		expect(bulkDeleteHeading('show', 2)).toBe('Delete 2 shows?');
		expect(bulkDeleteCheckboxLabel('movie', 1)).toBe(
			'Also delete the movie folder and its files from disk'
		);
		expect(bulkDeleteCheckboxLabel('show', 2)).toBe(
			'Also delete the show folders and their files from disk'
		);
	});

	it('states whether files are deleted in the confirmation', () => {
		expect(bulkDeleteDescription('movie', 2, false)).toBe(
			'Unseenarr forgets 2 movies. Removing them from Unseenarr cannot be undone. The movie folders and their files stay on disk.'
		);
		expect(bulkDeleteDescription('movie', 2, true)).toBe(
			'Unseenarr forgets 2 movies. Removing them from Unseenarr cannot be undone. The movie folders and their files will also be deleted from disk.'
		);
		expect(bulkDeleteDescription('show', 1, true)).toBe(
			'Unseenarr forgets 1 show. Removing it from Unseenarr cannot be undone. The show folder and its files will also be deleted from disk.'
		);
	});

	it('summarizes deleted and refused titles', () => {
		expect(
			bulkDeleteSummary('movie', {
				deleted: [
					{ id: 1, title: 'Alpha' },
					{ id: 2, title: 'Beta' }
				],
				refused: []
			})
		).toBe('Deleted 2 movies: Alpha, Beta.');
		expect(
			bulkDeleteSummary('show', {
				deleted: [],
				refused: [
					{
						id: 7,
						title: 'Gamma',
						code: 'active_downloads',
						message: 'The show has active downloads.'
					}
				]
			})
		).toBe('Deleted no shows. Not deleted 1 show. Gamma: The show has active downloads.');
		expect(
			bulkDeleteSummary('movie', {
				deleted: [{ id: 1, title: 'Alpha' }],
				refused: [
					{
						id: 2,
						title: 'Beta',
						code: 'active_downloads',
						message: 'The movie has active downloads.'
					}
				]
			})
		).toBe(
			'Deleted 1 movie: Alpha. Not deleted 1 movie. Beta: The movie has active downloads.'
		);
	});
});

import { describe, expect, it } from 'vite-plus/test';
import { activeEntry, entryFor, navEntries, navGroups, type NavEntry } from './nav.js';

describe('entryFor', () => {
	it('matches the first segment only', () => {
		expect(entryFor('library')?.title).toBe('Library');
		expect(entryFor('library/12/files')?.title).toBe('Library');
		expect(entryFor('/settings/indexers')?.title).toBe('Settings');
		expect(entryFor('libraryx')).toBeUndefined();
		expect(entryFor('settings/profiles')?.title).toBe('Settings');
	});

	it('lists the indexers page for indexers:read only', () => {
		const entry = navEntries.find((candidate) => candidate.path === 'settings/indexers');
		expect(entry?.anyOf).toEqual(['indexers:read']);
	});

	it('lists the indexer sync page for indexers:manage only', () => {
		const entry = navEntries.find((candidate) => candidate.path === 'settings/indexer-sync');
		expect(entry?.anyOf).toEqual(['indexers:manage']);
	});

	it('lists the notifications page for settings:read only', () => {
		const entry = navEntries.find((candidate) => candidate.path === 'settings/notifications');
		expect(entry?.anyOf).toEqual(['settings:read']);
	});

	it('guards the shows pages with library:read', () => {
		expect(entryFor('shows')?.title).toBe('TV shows');
		expect(entryFor('shows')?.anyOf).toEqual(['library:read']);
		expect(entryFor('shows/42')?.title).toBe('TV shows');
	});

	it('guards the collections pages with library:read', () => {
		expect(entryFor('collections')?.title).toBe('Collections');
		expect(entryFor('collections')?.anyOf).toEqual(['library:read']);
		expect(entryFor('collections/42')?.title).toBe('Collections');
	});

	it('guards the calendar page with library:read', () => {
		expect(entryFor('calendar')).toEqual({
			title: 'Calendar',
			path: 'calendar',
			anyOf: ['library:read']
		});
	});

	it('guards the wanted page with library:read', () => {
		expect(entryFor('wanted')).toEqual({
			title: 'Wanted',
			path: 'wanted',
			anyOf: ['library:read']
		});
	});

	it('guards the free-text search page with search:run', () => {
		expect(entryFor('search')).toEqual({
			title: 'Search',
			path: 'search',
			anyOf: ['search:run']
		});
	});

	it('lists the subtitle pages for library:read only', () => {
		for (const path of ['settings/language-profiles', 'settings/subtitles']) {
			const entry = navEntries.find((candidate) => candidate.path === path);
			expect(entry?.anyOf).toEqual(['library:read']);
		}
	});

	it('lists the tags page for library:read only', () => {
		const entry = navEntries.find((candidate) => candidate.path === 'settings/tags');
		expect(entry?.anyOf).toEqual(['library:read']);
	});

	it('lists the import exclusions page for library:read only', () => {
		const entry = navEntries.find(
			(candidate) => candidate.path === 'settings/import-exclusions'
		);
		expect(entry?.anyOf).toEqual(['library:read']);
	});

	it('lists My requests for requests:create and the inbox for requests:approve', () => {
		expect(entryFor('my-requests')).toEqual({
			title: 'My requests',
			path: 'my-requests',
			anyOf: ['requests:create']
		});
		expect(entryFor('my-requests/new')?.title).toBe('My requests');
		expect(entryFor('requests')).toEqual({
			title: 'Requests',
			path: 'requests',
			anyOf: ['requests:approve']
		});
	});

	it('guards the assistant page with ai:chat and lets ai:manage open settings', () => {
		expect(entryFor('assistant')).toEqual({
			title: 'Assistant',
			path: 'assistant',
			anyOf: ['ai:chat']
		});
		expect(entryFor('automations')).toEqual({
			title: 'Automations',
			path: 'automations',
			anyOf: ['ai:manage']
		});
		expect(entryFor('approvals')).toEqual({
			title: 'Approvals',
			path: 'approvals',
			anyOf: ['ai:manage']
		});
		expect(entryFor('settings')?.anyOf).toContain('ai:manage');
	});

	it('guards the import page with import:run', () => {
		expect(entryFor('import')?.anyOf).toEqual(['import:run']);
	});

	it('guards the seeding page with queue:read', () => {
		expect(entryFor('seeding')).toEqual({
			title: 'Seeding',
			path: 'seeding',
			anyOf: ['queue:read']
		});
	});

	it('lists the tasks page for system:tasks only', () => {
		const entry = navEntries.find((e) => e.path === 'system/tasks');
		expect(entry).toBeDefined();
		expect(entry?.anyOf).toEqual(['system:tasks']);
	});

	it('needs no permission for the home page and unknown pages', () => {
		expect(entryFor('')).toBeUndefined();
		expect(entryFor('nope')).toBeUndefined();
	});
});

describe('navGroups', () => {
	it('places every entry in exactly one group', () => {
		const grouped = navGroups.flatMap((group) => group.paths);
		expect(grouped.toSorted()).toEqual(navEntries.map((entry) => entry.path).toSorted());
	});
});

describe('activeEntry', () => {
	const active = (path: string, entries: readonly NavEntry[] = navEntries) => activeEntry(path, entries)?.path;

	it('picks the most specific entry', () => {
		expect(active('settings')).toBe('settings');
		expect(active('settings/profiles')).toBe('settings/profiles');
		expect(active('/settings/profiles/3')).toBe('settings/profiles');
		expect(active('system/tasks')).toBe('system/tasks');
		expect(active('system/logs')).toBe('system');
	});

	it('matches whole segments only', () => {
		expect(active('my-requests')).toBe('my-requests');
		expect(active('libraryx')).toBeUndefined();
		expect(active('')).toBeUndefined();
	});

	it('falls back to the parent when the child is not shown', () => {
		const shown = navEntries.filter((entry) => entry.path !== 'settings/profiles');
		expect(active('settings/profiles', shown)).toBe('settings');
	});
});

import type { Permission } from './session.svelte.js';

export interface NavEntry {
	title: string;
	/** First path segment under the app root, for example `library`. */
	path: string;
	/** Shown when the user holds any of these. */
	anyOf: readonly Permission[];
}

export const navEntries: readonly NavEntry[] = [
	{ title: 'Library', path: 'library', anyOf: ['library:read'] },
	{ title: 'TV shows', path: 'shows', anyOf: ['library:read'] },
	{ title: 'Collections', path: 'collections', anyOf: ['library:read'] },
	{ title: 'Add', path: 'add', anyOf: ['library:add'] },
	{ title: 'Assistant', path: 'assistant', anyOf: ['ai:chat'] },
	{ title: 'My requests', path: 'my-requests', anyOf: ['requests:create'] },
	{ title: 'Requests', path: 'requests', anyOf: ['requests:approve'] },
	{ title: 'Import', path: 'import', anyOf: ['import:run'] },
	{ title: 'Activity', path: 'activity', anyOf: ['queue:read'] },
	{
		title: 'Settings',
		path: 'settings',
		anyOf: ['settings:read', 'profiles:read', 'indexers:read', 'clients:read', 'library:read', 'ai:manage']
	},
	{ title: 'Profiles', path: 'settings/profiles', anyOf: ['profiles:read'] },
	{ title: 'Quality sizes', path: 'settings/quality-sizes', anyOf: ['profiles:read'] },
	{ title: 'Custom formats', path: 'settings/custom-formats', anyOf: ['profiles:read'] },
	{ title: 'TRaSH guides', path: 'settings/trash-guides', anyOf: ['profiles:read'] },
	{ title: 'Indexers', path: 'settings/indexers', anyOf: ['indexers:read'] },
	{ title: 'Notifications', path: 'settings/notifications', anyOf: ['settings:read'] },
	{ title: 'Language profiles', path: 'settings/language-profiles', anyOf: ['library:read'] },
	{ title: 'Subtitles', path: 'settings/subtitles', anyOf: ['library:read'] },
	{ title: 'Tags', path: 'settings/tags', anyOf: ['library:read'] },
	{ title: 'Users', path: 'users', anyOf: ['users:manage'] },
	{ title: 'Roles', path: 'roles', anyOf: ['roles:manage'] },
	{
		title: 'System',
		path: 'system',
		anyOf: ['system:tasks', 'system:logs', 'system:backup', 'system:audit']
	},
	{ title: 'Tasks', path: 'system/tasks', anyOf: ['system:tasks'] }
];

/**
 * The entry that owns `relativePath` (the path after the app root, without a
 * leading slash), or undefined when the page needs no permission.
 */
export function entryFor(relativePath: string): NavEntry | undefined {
	const segment = relativePath.replace(/^\/+/, '').split('/')[0];
	return navEntries.find((entry) => entry.path === segment);
}

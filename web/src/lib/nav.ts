import type { Permission } from './session.svelte.js';

export interface NavEntry {
	title: string;
	/** First path segment under the app root, for example `library`. */
	path: string;
	/** Shown when the user holds any of these. */
	anyOf: readonly Permission[];
}

export const navEntries = [
	{ title: 'Library', path: 'library', anyOf: ['library:read'] },
	{ title: 'TV shows', path: 'shows', anyOf: ['library:read'] },
	{ title: 'Calendar', path: 'calendar', anyOf: ['library:read'] },
	{ title: 'Collections', path: 'collections', anyOf: ['library:read'] },
	{ title: 'Wanted', path: 'wanted', anyOf: ['library:read'] },
	{ title: 'Search', path: 'search', anyOf: ['search:run'] },
	{ title: 'Add', path: 'add', anyOf: ['library:add'] },
	{ title: 'Assistant', path: 'assistant', anyOf: ['ai:chat'] },
	{ title: 'Automations', path: 'automations', anyOf: ['ai:manage'] },
	{ title: 'Approvals', path: 'approvals', anyOf: ['ai:manage'] },
	{ title: 'My requests', path: 'my-requests', anyOf: ['requests:create'] },
	{ title: 'Requests', path: 'requests', anyOf: ['requests:approve'] },
	{ title: 'Import', path: 'import', anyOf: ['import:run'] },
	{ title: 'Activity', path: 'activity', anyOf: ['queue:read'] },
	{ title: 'Seeding', path: 'seeding', anyOf: ['queue:read'] },
	{ title: 'Cross-seed', path: 'cross-seed', anyOf: ['queue:read', 'settings:manage'] },
	{
		title: 'Settings',
		path: 'settings',
		anyOf: ['settings:read', 'profiles:read', 'indexers:read', 'indexers:manage', 'clients:read', 'library:read', 'ai:manage']
	},
	{ title: 'Profiles', path: 'settings/profiles', anyOf: ['profiles:read'] },
	{ title: 'Quality sizes', path: 'settings/quality-sizes', anyOf: ['profiles:read'] },
	{ title: 'Custom formats', path: 'settings/custom-formats', anyOf: ['profiles:read'] },
	{ title: 'TRaSH guides', path: 'settings/trash-guides', anyOf: ['profiles:read'] },
	{ title: 'Indexers', path: 'settings/indexers', anyOf: ['indexers:read'] },
	{ title: 'Indexer sync', path: 'settings/indexer-sync', anyOf: ['indexers:manage'] },
	{ title: 'Notifications', path: 'settings/notifications', anyOf: ['settings:read'] },
	{ title: 'Language profiles', path: 'settings/language-profiles', anyOf: ['library:read'] },
	{ title: 'Server addresses', path: 'settings/server-addresses', anyOf: ['settings:manage'] },
	{ title: 'Subtitles', path: 'settings/subtitles', anyOf: ['library:read'] },
	{ title: 'Tags', path: 'settings/tags', anyOf: ['library:read'] },
	{ title: 'Import exclusions', path: 'settings/import-exclusions', anyOf: ['library:read'] },
	{ title: 'Users', path: 'users', anyOf: ['users:manage'] },
	{ title: 'Roles', path: 'roles', anyOf: ['roles:manage'] },
	{
		title: 'System',
		path: 'system',
		anyOf: ['system:tasks', 'system:logs', 'system:backup', 'system:audit']
	},
	{ title: 'Tasks', path: 'system/tasks', anyOf: ['system:tasks'] }
] as const satisfies readonly NavEntry[];

export type NavPath = (typeof navEntries)[number]['path'];

/**
 * The entry that owns `relativePath` (the path after the app root, without a
 * leading slash), or undefined when the page needs no permission.
 */
export function entryFor(relativePath: string): NavEntry | undefined {
	const segment = relativePath.replace(/^\/+/, '').split('/')[0];
	return navEntries.find((entry) => entry.path === segment);
}

/** Sidebar sections, in display order. Each entry belongs to exactly one. */
export const navGroups: readonly { title: string; paths: readonly string[] }[] = [
	{ title: 'Media', paths: ['library', 'shows', 'calendar', 'collections', 'wanted', 'search', 'add', 'import'] },
	{ title: 'Requests and activity', paths: ['assistant', 'automations', 'approvals', 'my-requests', 'requests', 'activity', 'seeding', 'cross-seed'] },
	{
		title: 'Configuration',
		paths: [
			'settings',
			'settings/profiles',
			'settings/quality-sizes',
			'settings/custom-formats',
			'settings/trash-guides',
			'settings/indexers',
			'settings/indexer-sync',
			'settings/notifications',
			'settings/language-profiles',
			'settings/server-addresses',
			'settings/subtitles',
			'settings/tags',
			'settings/import-exclusions'
		]
	},
	{ title: 'Administration', paths: ['users', 'roles', 'system', 'system/tasks'] }
];

/**
 * The most specific of `entries` that contains `relativePath`, so that
 * `settings/profiles` marks Profiles and not also Settings.
 */
export function activeEntry(
	relativePath: string,
	entries: readonly NavEntry[]
): NavEntry | undefined {
	const current = relativePath.replace(/^\/+/, '');
	let best: NavEntry | undefined;
	for (const entry of entries) {
		const contains = current === entry.path || current.startsWith(`${entry.path}/`);
		if (contains && entry.path.length > (best?.path.length ?? 0)) best = entry;
	}
	return best;
}

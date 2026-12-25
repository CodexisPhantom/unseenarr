import type { Permission } from './session.svelte.js';

/** The last use of a key, for a table cell. */
export function lastUsed(iso: string | null | undefined): string {
	if (!iso) return "Never";
	const date = new Date(iso);
	return Number.isNaN(date.getTime()) ? "Never" : date.toLocaleString();
}

/** The key as it appears in a list: the stored prefix, then dots. */
export function maskedKey(prefix: string): string {
	return `${prefix}…`;
}

export interface ApiKeyPreset {
	name: string;
	description: string;
	permissions: readonly Permission[];
}

export const apiKeyPresets: readonly ApiKeyPreset[] = [
	{
		name: 'Read-only',
		description: 'Browse the library and see downloads, indexers, clients, profiles and settings.',
		permissions: [
			'library:read',
			'queue:read',
			'indexers:read',
			'clients:read',
			'profiles:read',
			'settings:read'
		]
	},
	{
		name: 'Seerr',
		description: 'Connect Seerr to the Radarr and Sonarr compatibility API.',
		permissions: [
			'settings:read',
			'profiles:read',
			'library:read',
			'library:edit',
			'library:add',
			'library:delete',
			'search:run',
			'queue:read'
		]
	}
];

/** Permissions of a preset that the signed-in user holds. */
export function presetPermissions(
	preset: ApiKeyPreset,
	can: (permission: Permission) => boolean
): Permission[] {
	return preset.permissions.filter((permission) => can(permission));
}

import type { components } from './api/schema.js';

export type CompatAddress = components['schemas']['CompatAddressResource'];
export type AddressProfile = components['schemas']['AddressProfile'];
export type QualityProfile = components['schemas']['QualityProfile'];

export const mediaKinds = [
	{ value: 'movie', label: 'Movies (Radarr)' },
	{ value: 'show', label: 'TV shows (Sonarr)' }
] as const;

export function mediaKindLabel(kind: string): string {
	return kind === 'show' ? 'TV shows' : 'Movies';
}

/** The URL base to enter in Seerr for this address. */
export function urlBase(kind: string, slug: string): string {
	return kind === 'show' ? `/sonarr/${slug}` : `/radarr/${slug}`;
}

/** The values to copy into a Seerr Radarr or Sonarr server entry. */
export function copyForSeerr(address: CompatAddress): string {
	const names = address.profiles.map((profile) => profile.name).join(', ');
	return `URL base: ${urlBase(address.mediaKind, address.slug)}\nQuality profiles: ${names}`;
}

/** Moves one entry to another index, returning a new array. */
export function moveProfile(ids: readonly number[], from: number, to: number): number[] {
	const next = [...ids];
	if (from < 0 || from >= next.length) return next;
	const target = Math.min(Math.max(to, 0), next.length - 1);
	const [moved] = next.splice(from, 1);
	next.splice(target, 0, moved);
	return next;
}

/**
 * Profiles that can still be added to the address being edited: same media
 * kind and not attached to another address.
 */
export function availableProfiles(
	profiles: readonly QualityProfile[],
	addresses: readonly CompatAddress[],
	editing: CompatAddress | null,
	mediaKind: string,
	selectedIds: readonly number[]
): QualityProfile[] {
	const taken = new Set<number>();
	for (const address of addresses) {
		if (editing && address.id === editing.id) continue;
		for (const profile of address.profiles) taken.add(profile.id);
	}
	return profiles
		.filter((profile) => profile.mediaKind === mediaKind)
		.filter((profile) => !taken.has(profile.id) && !selectedIds.includes(profile.id))
		.sort((a, b) => a.name.localeCompare(b.name) || a.id - b.id);
}

/** Shared helpers for the bulk edit dialogs on the library and shows pages. */

export interface BulkMovieEdit {
	monitored?: boolean;
	minimumAvailability?: string;
	addTags?: number[];
	removeTags?: number[];
	qualityProfileId?: number;
}

export interface BulkSeasonEdit {
	seasonNumber: number;
	monitored: boolean;
}

export interface BulkShowEdit {
	monitored?: boolean;
	monitorNewItems?: string;
	seriesType?: string;
	addTags?: number[];
	removeTags?: number[];
	qualityProfileId?: number;
	seasons?: BulkSeasonEdit[];
}

/** Toggles `id` in a selection, keeping the other ids and their order. */
export function toggleId(selected: readonly number[], id: number): number[] {
	return selected.includes(id)
		? selected.filter((candidate) => candidate !== id)
		: [...selected, id];
}

/** Season numbers (specials excluded) present on any of `shows`, ascending. */
export function distinctSeasonNumbers(
	shows: readonly { seasons: readonly { seasonNumber: number }[] }[]
): number[] {
	const numbers = new Set<number>();
	for (const show of shows) {
		for (const season of show.seasons) {
			if (season.seasonNumber > 0) numbers.add(season.seasonNumber);
		}
	}
	return [...numbers].sort((a, b) => a - b);
}

function hasTagChange(edit: BulkMovieEdit | BulkShowEdit): boolean {
	return (
		(edit.addTags?.length ?? 0) > 0 ||
		(edit.removeTags?.length ?? 0) > 0 ||
		edit.qualityProfileId !== undefined
	);
}

export function movieEditHasChanges(edit: BulkMovieEdit): boolean {
	return (
		edit.monitored !== undefined ||
		edit.minimumAvailability !== undefined ||
		hasTagChange(edit)
	);
}

export function showEditHasChanges(edit: BulkShowEdit): boolean {
	return (
		edit.monitored !== undefined ||
		edit.monitorNewItems !== undefined ||
		edit.seriesType !== undefined ||
		(edit.seasons?.length ?? 0) > 0 ||
		hasTagChange(edit)
	);
}

export function movieBulkBody(
	ids: readonly number[],
	edit: BulkMovieEdit
): { ids: number[] } & BulkMovieEdit {
	const body: { ids: number[] } & BulkMovieEdit = { ids: [...ids] };
	if (edit.monitored !== undefined) body.monitored = edit.monitored;
	if (edit.minimumAvailability !== undefined) {
		body.minimumAvailability = edit.minimumAvailability;
	}
	if (edit.addTags && edit.addTags.length > 0) body.addTags = [...edit.addTags];
	if (edit.removeTags && edit.removeTags.length > 0) {
		body.removeTags = [...edit.removeTags];
	}
	if (edit.qualityProfileId !== undefined) {
		body.qualityProfileId = edit.qualityProfileId;
	}
	return body;
}

export function showBulkBody(
	ids: readonly number[],
	edit: BulkShowEdit
): { ids: number[] } & BulkShowEdit {
	const body: { ids: number[] } & BulkShowEdit = { ids: [...ids] };
	if (edit.monitored !== undefined) body.monitored = edit.monitored;
	if (edit.monitorNewItems !== undefined) {
		body.monitorNewItems = edit.monitorNewItems;
	}
	if (edit.seriesType !== undefined) {
		body.seriesType = edit.seriesType;
	}
	if (edit.addTags && edit.addTags.length > 0) body.addTags = [...edit.addTags];
	if (edit.removeTags && edit.removeTags.length > 0) {
		body.removeTags = [...edit.removeTags];
	}
	if (edit.qualityProfileId !== undefined) {
		body.qualityProfileId = edit.qualityProfileId;
	}
	if (edit.seasons && edit.seasons.length > 0) body.seasons = [...edit.seasons];
	return body;
}

import { describe, expect, it } from 'vite-plus/test';
import {
	createDraftSpec,
	defaultFieldsFor,
	draftOf,
	draftProblem,
	draftToPayload,
	fieldValue,
	problemMessage,
	setFieldValue,
	specSummary,
	specificationTypesForKind,
	specTypeInfo,
	type CustomFormat
} from './custom-formats.js';

describe('custom-formats helpers', () => {
	it('creates a new draft with one default specification', () => {
		const draft = draftOf(null);
		expect(draft.name).toBe('');
		expect(draft.includeCustomFormatWhenRenaming).toBe(false);
		expect(draft.specifications).toHaveLength(1);
		expect(draft.specifications[0].implementation).toBe('ReleaseTitleSpecification');
		expect(draftProblem(draft)).toBe('The name must not be empty.');
	});

	it('keeps the kind of an existing show format in the draft and payload', () => {
		const format: CustomFormat = {
			id: 3,
			name: 'Season packs',
			mediaKind: 'show',
			includeCustomFormatWhenRenaming: false,
			specifications: [],
			trashSynced: false,
			createdAt: '2026-01-01T00:00:00.000Z',
			updatedAt: '2026-01-01T00:00:00.000Z'
		};
		const draft = draftOf(format);
		expect(draft.mediaKind).toBe('show');
		expect(draftToPayload(draft).mediaKind).toBe('show');
		expect(draftOf(null).mediaKind).toBe('movie');
	});

	it('offers condition types for the kind of the format', () => {
		const movie = specificationTypesForKind('movie').map((item) => item.implementation);
		const show = specificationTypesForKind('show').map((item) => item.implementation);
		expect(movie).toContain('EditionSpecification');
		expect(movie).not.toContain('ReleaseTypeSpecification');
		expect(show).toContain('ReleaseTypeSpecification');
		expect(show).not.toContain('EditionSpecification');
		expect(show).not.toContain('QualityModifierSpecification');
		expect(show).not.toContain('YearSpecification');
	});

	it('summarises a release type condition with its label', () => {
		const spec = createDraftSpec('ReleaseTypeSpecification');
		expect(fieldValue(spec.fields, 'value')).toBe(1);
		expect(specSummary(spec)).toBe('Release Type: Episode');
	});

	it('rejects a condition type that does not apply to the kind', () => {
		const draft = draftOf(null);
		draft.name = 'Wrong kind';
		draft.mediaKind = 'show';
		draft.specifications = [createDraftSpec('EditionSpecification')];
		expect(draftProblem(draft)).toBe('A condition type does not apply to a TV show format.');
	});

	it('strips local keys when serializing draft to API payload', () => {
		const draft = draftOf(null);
		draft.name = '  x265  ';
		const payload = draftToPayload(draft);
		expect(payload.name).toBe('x265');
		expect('key' in payload.specifications[0]).toBe(false);
		expect(draftProblem(draft)).toBe('');
	});

	it('gets and updates specification field values', () => {
		const fields = defaultFieldsFor('SizeSpecification');
		expect(fieldValue(fields, 'min')).toBe(0);
		expect(fieldValue(fields, 'max')).toBe(50);

		const updated = setFieldValue(fields, 'min', 10);
		expect(fieldValue(updated, 'min')).toBe(10);
		expect(fieldValue(updated, 'max')).toBe(50);

		const withExtra = setFieldValue(updated, 'custom', true);
		expect(fieldValue(withExtra, 'custom')).toBe(true);
	});

	it('rejects an empty or inverted range condition', () => {
		const draft = draftOf(null);
		draft.name = 'Size';
		draft.specifications = [createDraftSpec('SizeSpecification')];
		expect(draftProblem(draft)).toBe('');
		const size = draft.specifications[0];
		size.fields = setFieldValue(size.fields, 'min', null);
		expect(draftProblem(draft)).toBe('Size needs a minimum and maximum.');
		size.fields = setFieldValue(size.fields, 'min', 10);
		size.fields = setFieldValue(size.fields, 'max', 10);
		expect(draftProblem(draft)).toBe('Size maximum must be greater than the minimum.');

		const year = createDraftSpec('YearSpecification');
		year.fields = setFieldValue(year.fields, 'min', 2025);
		year.fields = setFieldValue(year.fields, 'max', 2020);
		draft.specifications = [year];
		expect(draftProblem(draft)).toBe('Year maximum must be at least the minimum.');
	});

	it('formats summaries for different condition types', () => {
		const res = createDraftSpec('ResolutionSpecification');
		res.negate = true;
		expect(specSummary(res)).toBe('Not Resolution: 1080p');

		const size = createDraftSpec('SizeSpecification');
		expect(specSummary(size)).toBe('Size: 0–50 GiB');

		const named = createDraftSpec('ReleaseTitleSpecification');
		named.name = 'HEVC';
		expect(specSummary(named)).toBe('HEVC');

		expect(specTypeInfo('UnknownSpecification').label).toBe('UnknownSpecification');
	});

	it('formats RFC 9457 validation errors with field and position details', () => {
		expect(
			problemMessage({
				title: 'Validation failed',
				errors: [
					{
						field: 'specifications[0].fields.value',
						message: 'invalid regex at position 3: Unmatched close paren'
					}
				]
			})
		).toBe(
			'specifications[0].fields.value: invalid regex at position 3: Unmatched close paren'
		);
	});
});

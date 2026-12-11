export function totpSecretFromUri(uri: string): string {
	try {
		return new URL(uri).searchParams.get('secret') ?? '';
	} catch {
		return '';
	}
}

export function formatBackupCodes(codes: string[]): string {
	return codes.join('\n');
}

/**
 * True when the server says this user must set up a second factor before
 * using the API (`twoFactorRequired` on `/api/v1/me`, #325).
 */
export function needsTwoFactorSetup(
	user: { twoFactorRequired: boolean } | null | undefined
): boolean {
	return user?.twoFactorRequired === true;
}

export function needsTwoFactorChallenge(data: unknown): boolean {
	return (
		typeof data === 'object' &&
		data !== null &&
		'twoFactorRedirect' in data &&
		data.twoFactorRedirect === true
	);
}

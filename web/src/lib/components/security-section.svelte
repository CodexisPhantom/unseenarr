<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { authClient } from '#lib/auth-client.js';
	import { formatBackupCodes, totpSecretFromUri } from '#lib/auth-security.js';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { events } from '#lib/events.svelte.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { session } from '#lib/session.svelte.js';

	let password = $state('');
	let currentPassword = $state('');
	let newPassword = $state('');
	let confirmPassword = $state('');
	let passwordFailure = $state('');
	let passwordFieldErrors = $state<Record<string, string>>({});
	let passkeyName = $state('My passkey');
	let failure = $state('');
	let setup = $state<{ secret: string; backupCodes: string[]; verified: boolean } | null>(null);
	let verificationCode = $state('');
	let verificationPending = $state(false);
	let copied = $state(false);
	let removingPasskey = $state<{ id: string; name: string } | null>(null);
	const requireTwoFactorLabels: Record<string, string> = {
		off: 'Off',
		owners: 'Owners',
		all: 'Everyone'
	};
	const queryClient = useQueryClient();

	const passkeys = createQuery(() => ({
		queryKey: ['passkeys'],
		queryFn: async () => {
			const { data, error } = await authClient.passkey.listUserPasskeys();
			if (!data) throw new Error(error?.message ?? 'Passkeys could not be loaded.');
			return data;
		}
	}));

	// Who must have a second factor (#325). Only loaded with `settings:read`;
	// an unenrolled user who may not read it simply sees no policy block, and
	// the enrolment above still works while the API refuses the rest.
	const canReadSettings = $derived(session.can('settings:read'));
	const canManageSettings = $derived(session.can('settings:manage'));
	const authSettings = createQuery(() => ({
		queryKey: ['auth-settings'],
		enabled: canReadSettings,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/auth');
			if (!data) throw new Error(error?.detail ?? 'The auth settings could not be loaded.');
			return data;
		}
	}));

	let requireTwoFactor = $state('off');
	let sessionDays = $state<number | null>(30);
	let settingsFailure = $state('');
	let settingsFieldErrors = $state<Record<string, string>>({});
	$effect(() => {
		if (authSettings.data) {
			requireTwoFactor = authSettings.data.requireTwoFactor;
			sessionDays = authSettings.data.sessionDays;
		}
	});

	/** An emptied number input binds as `null`: it is not a change. */
	function changedNumber(value: unknown, saved: number): value is number {
		return typeof value === 'number' && Number.isFinite(value) && value !== saved;
	}

	const authSettingsDirty = $derived(
		!!authSettings.data &&
			(requireTwoFactor !== authSettings.data.requireTwoFactor ||
				changedNumber(sessionDays, authSettings.data.sessionDays))
	);
	const authSettingsOverridden = $derived(
		authSettings.data?.overridden.includes('requireTwoFactor') ?? false
	);
	const sessionDaysOverridden = $derived(
		authSettings.data?.overridden.includes('sessionDays') ?? false
	);
	const saveAuthSettings = createMutation(() => ({
		mutationFn: async (patch: { requireTwoFactor?: string; sessionDays?: number }) => {
			const { error } = await api.PUT('/api/v1/settings/auth', {
				body: patch
			});
			if (error) throw problemError(error);
		},
		onSuccess: async () => {
			settingsFailure = '';
			settingsFieldErrors = {};
			await queryClient.invalidateQueries({ queryKey: ['auth-settings'] });
			await session.load();
		},
		onError: (error) => {
			const applied = applyError(error, { fields: ['requireTwoFactor', 'sessionDays'] });
			settingsFieldErrors = applied.fields;
			settingsFailure = applied.formError;
		}
	}));

	function saveAuthenticationPolicy() {
		const current = authSettings.data;
		if (!current) return;
		const patch: { requireTwoFactor?: string; sessionDays?: number } = {};
		if (requireTwoFactor !== current.requireTwoFactor) patch.requireTwoFactor = requireTwoFactor;
		if (changedNumber(sessionDays, current.sessionDays)) patch.sessionDays = sessionDays;
		if (Object.keys(patch).length > 0) saveAuthSettings.mutate(patch);
	}

	const changePassword = createMutation(() => ({
		mutationFn: async () => {
			const { error } = await api.PUT('/api/v1/me/password', {
				body: { currentPassword, newPassword }
			});
			if (error) throw problemError(error);
		},
		onSuccess: async () => {
			passwordFailure = '';
			passwordFieldErrors = {};
			currentPassword = '';
			newPassword = '';
			confirmPassword = '';
			events.disconnect();
			queryClient.clear();
			session.me = null;
			await goto(resolve('/login?passwordChanged=1'), { invalidateAll: true });
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['currentPassword', 'newPassword']
			});
			passwordFieldErrors = applied.fields;
			passwordFailure = applied.formError;
		}
	}));

	function submitPasswordChange() {
		passwordFailure = '';
		passwordFieldErrors = {};
		if (newPassword !== confirmPassword) {
			passwordFieldErrors = { confirmPassword: 'The new passwords do not match.' };
			return;
		}
		changePassword.mutate();
	}

	const enableTwoFactor = createMutation(() => ({
		mutationFn: async () => {
			const { data, error } = await authClient.twoFactor.enable({
				password,
				method: 'totp',
				issuer: 'Unseenarr'
			});
			if (!data) throw new Error(error?.message ?? 'Two-factor authentication could not be enabled.');
			return data;
		},
		onSuccess: (data) => {
			if (data.method !== 'totp') {
				failure = 'The authenticator setup returned an unexpected response.';
				return;
			}
			setup = {
				secret: totpSecretFromUri(data.totpURI),
				backupCodes: data.backupCodes,
				verified: false
			};
			password = '';
		},
		onError: (error) => (failure = error.message)
	}));

	async function verifySetup() {
		if (!setup) return;
		failure = '';
		verificationPending = true;
		try {
			const { error } = await authClient.twoFactor.verifyTotp({ code: verificationCode.trim() });
			if (error) {
				failure = error.message || 'That code was not accepted. Check it and try again.';
				return;
			}
			setup = { ...setup, verified: true };
			verificationCode = '';
			if (session.me) {
				session.me = {
					...session.me,
					user: { ...session.me.user, twoFactorEnabled: true, twoFactorRequired: false }
				};
			}
		} catch {
			failure = 'That code was not accepted. Check it and try again.';
		} finally {
			verificationPending = false;
		}
	}

	const disableTwoFactor = createMutation(() => ({
		mutationFn: async () => {
			const { error } = await authClient.twoFactor.disable({ password });
			if (error) throw new Error(error.message ?? 'Two-factor authentication could not be disabled.');
		},
		onSuccess: () => {
			password = '';
			setup = null;
			if (session.me) {
				session.me = {
					...session.me,
					user: { ...session.me.user, twoFactorEnabled: false }
				};
			}
		},
		onError: (error) => (failure = error.message)
	}));

	const addPasskey = createMutation(() => ({
		mutationFn: async () => {
			const { data, error } = await authClient.passkey.addPasskey({ name: passkeyName.trim() });
			if (!data) throw new Error(error?.message ?? 'The passkey could not be registered.');
		},
		onSuccess: async () => {
			failure = '';
			await queryClient.invalidateQueries({ queryKey: ['passkeys'] });
		},
		onError: (error) => (failure = error.message)
	}));

	const removePasskey = createMutation(() => ({
		mutationFn: async (id: string) => {
			const { error } = await authClient.passkey.deletePasskey({ id });
			if (error) throw new Error(error.message ?? 'The passkey could not be removed.');
		},
		onSuccess: async () => {
			failure = '';
			await queryClient.invalidateQueries({ queryKey: ['passkeys'] });
		},
		onError: (error) => (failure = error.message)
	}));

	async function copyBackupCodes() {
		if (!setup) return;
		try {
			await navigator.clipboard.writeText(formatBackupCodes(setup.backupCodes));
			copied = true;
		} catch {
			failure = 'The recovery codes could not be copied. Select them and copy them by hand.';
		}
	}
</script>

<section aria-labelledby="security-heading" class="grid gap-4">
	<div>
		<h2 id="security-heading" class="text-lg font-semibold">Security</h2>
		<p class="mt-1 text-sm text-muted-foreground">
			Protect your account with an authenticator app or a passkey.
		</p>
	</div>

	{#if session.me?.user.twoFactorRequired}
		<p role="alert" class="text-sm text-destructive">
			Two-factor authentication is required for your account. Set up an authenticator app or a
			passkey to continue.
		</p>
	{/if}

	<div class="grid gap-3 rounded-lg border p-4">
		<div>
			<h3 class="font-medium">Password</h3>
			<p class="text-sm text-muted-foreground">
				Change the password you use to sign in. Changing it signs you out on every device,
				including this one.
			</p>
		</div>
		<form
			class="grid max-w-sm gap-3"
			onsubmit={(event) => {
				event.preventDefault();
				submitPasswordChange();
			}}
		>
			<div class="grid gap-2">
				<Label for="current-password">Current password</Label>
				<Input
					id="current-password"
					type="password"
					autocomplete="current-password"
					required
					bind:value={currentPassword}
				/>
				<FieldError message={passwordFieldErrors.currentPassword} />
			</div>
			<div class="grid gap-2">
				<Label for="new-password">New password</Label>
				<Input
					id="new-password"
					type="password"
					autocomplete="new-password"
					minlength={10}
					maxlength={128}
					aria-describedby="new-password-hint"
					required
					bind:value={newPassword}
				/>
				<p id="new-password-hint" class="text-xs text-muted-foreground">10 to 128 characters.</p>
				<FieldError message={passwordFieldErrors.newPassword} />
			</div>
			<div class="grid gap-2">
				<Label for="confirm-password">Confirm new password</Label>
				<Input
					id="confirm-password"
					type="password"
					autocomplete="new-password"
					required
					bind:value={confirmPassword}
				/>
				<FieldError message={passwordFieldErrors.confirmPassword} />
			</div>
			{#if passwordFailure}
				<p role="alert" class="text-sm text-destructive">{passwordFailure}</p>
			{/if}
			<div>
				<Button type="submit" disabled={changePassword.isPending}>
					{changePassword.isPending ? 'Changing…' : 'Change password'}
				</Button>
			</div>
		</form>
	</div>

	<div class="grid gap-3 rounded-lg border p-4">
		<div>
			<h3 class="font-medium">Authenticator app</h3>
			<p class="text-sm text-muted-foreground">
				{session.me?.user.twoFactorEnabled
					? 'Two-factor authentication is on.'
					: 'Add a time-based code when you sign in.'}
			</p>
		</div>

		{#if setup}
			<div class="grid gap-3">
				<p class="text-sm">
					Enter this setup key in your authenticator app.
				</p>
				<code class="rounded-md border bg-muted p-3 font-mono text-sm break-all select-all">{setup.secret}</code>
				{#if setup.verified}
					<p class="text-sm">
						Save the recovery codes somewhere safe. Each code works once.
					</p>
					<div class="grid gap-2">
						<div class="flex items-center justify-between gap-2">
							<Label for="backup-codes">Recovery codes</Label>
							<Button type="button" variant="outline" size="sm" onclick={copyBackupCodes}>
								{copied ? 'Copied' : 'Copy codes'}
							</Button>
						</div>
						<textarea
							id="backup-codes"
							readonly
							class="min-h-28 w-full rounded-md border bg-muted p-3 font-mono text-sm focus-visible:ring-2 focus-visible:ring-ring"
							>{formatBackupCodes(setup.backupCodes)}</textarea
						>
					</div>
					<Button type="button" onclick={() => (setup = null)}>Done</Button>
				{:else}
					<form
						class="flex flex-wrap items-end gap-3"
						onsubmit={(event) => {
							event.preventDefault();
							verifySetup();
						}}
					>
						<div class="grid gap-2">
							<Label for="setup-verification-code">Authenticator code</Label>
							<Input
								id="setup-verification-code"
								autocomplete="one-time-code"
								inputmode="numeric"
								pattern="[0-9]{6}"
								maxlength={6}
								required
								bind:value={verificationCode}
							/>
						</div>
						<Button type="submit" disabled={verificationCode.trim().length !== 6 || verificationPending}>
							{verificationPending ? 'Verifying…' : 'Verify code'}
						</Button>
					</form>
				{/if}
				{#if failure}
					<p role="alert" class="text-sm text-destructive">{failure}</p>
				{/if}
				</div>
		{:else if session.me?.user.twoFactorEnabled}
			<form
				class="flex flex-wrap items-end gap-3"
				onsubmit={(event) => {
					event.preventDefault();
					failure = '';
					disableTwoFactor.mutate();
				}}
			>
				<div class="grid gap-2">
					<Label for="disable-two-factor-password">Password to turn off</Label>
					<Input id="disable-two-factor-password" type="password" autocomplete="current-password" required bind:value={password} />
				</div>
				<Button type="submit" variant="outline" disabled={disableTwoFactor.isPending}>
					Turn off
				</Button>
			</form>
		{:else}
			<form
				class="flex flex-wrap items-end gap-3"
				onsubmit={(event) => {
					event.preventDefault();
					failure = '';
					enableTwoFactor.mutate();
				}}
			>
				<div class="grid gap-2">
					<Label for="enable-two-factor-password">Confirm with your password</Label>
					<Input id="enable-two-factor-password" type="password" autocomplete="current-password" required bind:value={password} />
				</div>
				<Button type="submit" disabled={enableTwoFactor.isPending}>
					{enableTwoFactor.isPending ? 'Setting up…' : 'Set up authenticator'}
				</Button>
			</form>
		{/if}
	</div>

	<div class="grid gap-3 rounded-lg border p-4">
		<div>
			<h3 class="font-medium">Passkeys</h3>
			<p class="text-sm text-muted-foreground">
				Sign in with a device, security key, or password manager.
			</p>
		</div>
		<form
			class="flex flex-wrap items-end gap-3"
			onsubmit={(event) => {
				event.preventDefault();
				failure = '';
				addPasskey.mutate();
			}}
		>
			<div class="grid gap-2">
				<Label for="passkey-name">Passkey name</Label>
				<Input id="passkey-name" maxlength={64} required bind:value={passkeyName} />
			</div>
			<Button type="submit" disabled={addPasskey.isPending}>
				{addPasskey.isPending ? 'Waiting for device…' : 'Add passkey'}
			</Button>
		</form>

		{#if passkeys.isPending}
			<p class="text-sm text-muted-foreground">Loading passkeys…</p>
		{:else if passkeys.isError}
			<p class="text-sm text-destructive">{passkeys.error.message}</p>
		{:else if passkeys.data.length === 0}
			<p class="text-sm text-muted-foreground">You have no passkeys yet.</p>
		{:else}
			<ul class="grid gap-2">
				{#each passkeys.data as passkey (passkey.id)}
					<li class="flex items-center justify-between gap-3 border-t pt-3">
						<span class="min-w-0 truncate text-sm font-medium">{passkey.name || 'Passkey'}</span>
						<Button
							type="button"
							variant="outline"
							size="sm"
							disabled={removePasskey.isPending}
							onclick={() =>
								(removingPasskey = { id: passkey.id, name: passkey.name || 'Passkey' })}
						>
							Remove
						</Button>
					</li>
				{/each}
			</ul>
		{/if}
	</div>

	<AlertDialog.Root
		open={removingPasskey !== null}
		onOpenChange={(open) => !open && (removingPasskey = null)}
	>
		<AlertDialog.Content>
			<AlertDialog.Header>
				<AlertDialog.Title>Remove this passkey?</AlertDialog.Title>
				<AlertDialog.Description>
					{removingPasskey?.name} can no longer be used to sign in. Other ways to sign in stay. If
					two-factor authentication is required for your account, this is your last passkey, and you
					have no authenticator app, you must set up a second factor again to use the app.
				</AlertDialog.Description>
			</AlertDialog.Header>
			<AlertDialog.Footer>
				<AlertDialog.Cancel>Cancel</AlertDialog.Cancel>
				<AlertDialog.Action
					onclick={() => {
						if (removingPasskey) removePasskey.mutate(removingPasskey.id);
						removingPasskey = null;
					}}
				>
					Remove
				</AlertDialog.Action>
			</AlertDialog.Footer>
		</AlertDialog.Content>
	</AlertDialog.Root>

	{#if authSettings.data}
		{@const current = authSettings.data}
		<div class="grid gap-3 rounded-lg border p-4">
			<div>
				<h3 class="font-medium">Authentication policy</h3>
				<p class="mt-1 text-sm text-muted-foreground">
					Who must use a second factor, and how long a session lasts.
				</p>
			</div>
			<form
				class="grid gap-3"
				onsubmit={(event) => {
					event.preventDefault();
					saveAuthenticationPolicy();
				}}
			>
				<div class="grid gap-2">
					<Label for="require-two-factor">Required two-factor authentication</Label>
					<p class="text-sm text-muted-foreground">
						Users with neither an authenticator app nor a passkey cannot use the app until they
						set one up. API keys are not affected.
					</p>
					<Select.Root
						type="single"
						bind:value={requireTwoFactor}
						disabled={!canManageSettings || authSettingsOverridden}
					>
						<Select.Trigger id="require-two-factor" class="w-56">
							{requireTwoFactorLabels[requireTwoFactor] ?? requireTwoFactor}
						</Select.Trigger>
						<Select.Content>
							<Select.Item value="off" label="Off" />
							<Select.Item value="owners" label="Owners" />
							<Select.Item value="all" label="Everyone" />
						</Select.Content>
					</Select.Root>
					<FieldError message={settingsFieldErrors.requireTwoFactor} />
					{#if authSettingsOverridden}
						<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
					{/if}
					{#if current.overridden.includes('requireTwoFactor')}
						<p class="text-xs text-muted-foreground">
							Set by <code>UNSEENARR_SETTING_AUTH_REQUIRE_TWO_FACTOR</code>. Change it there.
						</p>
					{/if}
				</div>
				<div class="grid gap-2">
					<Label for="session-days">Session length, in days</Label>
					<p class="text-sm text-muted-foreground">
						The library extends a session while you use the app. Changes apply after a restart.
					</p>
					<Input
						id="session-days"
						type="number"
						min="1"
						max="3650"
						step="1"
						class="w-40"
						disabled={!canManageSettings || sessionDaysOverridden}
						bind:value={sessionDays}
					/>
					<FieldError message={settingsFieldErrors.sessionDays} />
					{#if sessionDaysOverridden}
						<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
					{/if}
					{#if current.overridden.includes('sessionDays')}
						<p class="text-xs text-muted-foreground">
							Set by <code>UNSEENARR_SETTING_AUTH_SESSION_DAYS</code>. Change it there.
						</p>
					{/if}
				</div>
				{#if settingsFailure}
					<p role="alert" class="text-sm text-destructive">{settingsFailure}</p>
				{/if}
				{#if canManageSettings}
					<div>
						<Button type="submit" disabled={!authSettingsDirty || saveAuthSettings.isPending}>
							Save
						</Button>
					</div>
				{/if}
			</form>
		</div>
	{/if}

	{#if failure && !setup}
		<p role="alert" class="text-sm text-destructive">{failure}</p>
	{/if}
</section>

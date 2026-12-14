<script lang="ts">
	const generatedId = $props.id();
	let {
		message,
		class: className,
		id: explicitId
	}: { message?: string; class?: string; id?: string } = $props();
	const id = $derived(explicitId ?? generatedId);

	function associateWithControl(element: HTMLParagraphElement) {
		if (!message) return;

		const focusable = 'input, textarea, select, button, [role="combobox"], [role="checkbox"]';
		let sibling = element.previousElementSibling;
		let control: Element | null = null;
		while (sibling && !control) {
			if (sibling.matches(focusable)) control = sibling;
			else {
				const nested = sibling.querySelectorAll(focusable);
				control = nested.length ? nested[nested.length - 1] : null;
			}
			sibling = sibling.previousElementSibling;
		}
		if (!control) return;

		const previousDescription = control.getAttribute('aria-describedby');
		const descriptions = previousDescription?.split(/\s+/).filter(Boolean) ?? [];
		if (!descriptions.includes(id)) descriptions.push(id);
		control.setAttribute('aria-describedby', descriptions.join(' '));
		const previousInvalid = control.getAttribute('aria-invalid');
		control.setAttribute('aria-invalid', 'true');

		return () => {
			if (previousDescription === null) control?.removeAttribute('aria-describedby');
			else control?.setAttribute('aria-describedby', previousDescription);
			if (previousInvalid === null) control?.removeAttribute('aria-invalid');
			else control?.setAttribute('aria-invalid', previousInvalid);
		};
	}
</script>

{#if message}
	<p {@attach associateWithControl} {id} role="alert" class={className || 'text-sm text-destructive'}>
		{message}
	</p>
{/if}

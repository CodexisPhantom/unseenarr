<script lang="ts">
	let { message, class: className }: { message?: string; class?: string } = $props();
</script>

{#if message}
	<p class={className || 'text-sm text-destructive'}>{message}</p>
{/if}

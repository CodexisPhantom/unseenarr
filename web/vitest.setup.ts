// jsdom lacks a few browser APIs that bits-ui components touch while
// mounting. Stub them only where they are missing (component tests).
if (typeof window !== 'undefined') {
	if (typeof window.ResizeObserver === 'undefined') {
		window.ResizeObserver = class {
			observe() {}
			unobserve() {}
			disconnect() {}
		};
	}
	if (typeof window.matchMedia !== 'function') {
		window.matchMedia = (query: string) => ({
			matches: false,
			media: query,
			onchange: null,
			addListener() {},
			removeListener() {},
			addEventListener() {},
			removeEventListener() {},
			dispatchEvent: () => false
		});
	}
	if (typeof Element.prototype.scrollIntoView !== 'function') {
		Element.prototype.scrollIntoView = () => {};
	}
	if (typeof Element.prototype.hasPointerCapture !== 'function') {
		Element.prototype.hasPointerCapture = () => false;
	}
	if (typeof Element.prototype.releasePointerCapture !== 'function') {
		Element.prototype.releasePointerCapture = () => {};
	}
	if (typeof Element.prototype.setPointerCapture !== 'function') {
		Element.prototype.setPointerCapture = () => {};
	}
}

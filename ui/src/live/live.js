// The Live updates switch of a feed page (chapter 16 §4.4; 19 §5.3; ADR 0020 A23). The
// server draws the switch, hidden without JavaScript, with the address of the page's own
// stream; switched on, the page subscribes to it and, when a change arrives, reads itself
// again and puts the new rows in place of the old, so the rows are always the server's.
// Several changes in quick succession are one read. Switched off, or when the page is
// left, the stream is closed.

/** How long to wait after a change for more of them, in milliseconds. */
const SETTLE = 300;

/**
 * `HH:MM` in UTC, as the rows' own times are shown.
 *
 * @param {Date} d
 * @return {string}
 */
function clock( d ) {
	return d.toISOString().slice( 11, 16 );
}

/**
 * Wires the switch of a page that has one, marked `data-ts-live`.
 *
 * @param {Document} doc
 * @param {{
 *   EventSource?: any,
 *   fetch: function(string, Object): Promise<any>,
 *   location: { href: string },
 *   setTimeout: function(Function, number): any,
 *   clearTimeout: function(any): void,
 *   DOMParser: any,
 *   addEventListener?: function(string, Function): void
 * }} win
 */
export function initLive( doc, win ) {
	const root = /** @type {HTMLElement|null} */ ( doc.querySelector( '[data-ts-live]' ) );
	const region = doc.querySelector( '[data-ts-live-region]' );
	if ( !root || !region || !win.EventSource ) {
		return;
	}
	const input = /** @type {HTMLInputElement|null} */ ( root.querySelector( 'input[type="checkbox"]' ) );
	const status = root.querySelector( '.ts-live__status' );
	const stream = root.dataset.stream;
	if ( !input || !stream ) {
		return;
	}
	root.hidden = false;
	/** @type {any} */
	let source = null;
	/** @type {any} */
	let timer = null;
	let reading = false;
	let again = false;

	function say( /** @type {string} */ text ) {
		if ( status ) {
			status.textContent = text;
		}
	}

	async function refresh() {
		if ( reading ) {
			again = true;
			return;
		}
		reading = true;
		try {
			const r = await win.fetch( win.location.href, { credentials: 'same-origin', headers: { Accept: 'text/html' } } );
			if ( r.ok ) {
				const page = new win.DOMParser().parseFromString( await r.text(), 'text/html' );
				const fresh = page.querySelector( '[data-ts-live-region]' );
				// Still on: a read that ends after the switch went off changes nothing.
				if ( fresh && source ) {
					const rows = Array.from( fresh.childNodes, ( n ) => doc.importNode( n, true ) );
					region.replaceChildren( ...rows );
					say( ( root.dataset.updated || '' ).replace( '$1', clock( new Date() ) ) );
				}
			}
		} catch ( e ) {
			// The next change reads again.
		}
		reading = false;
		if ( again ) {
			again = false;
			refresh();
		}
	}

	function stop() {
		if ( source ) {
			source.close();
			source = null;
		}
		if ( timer !== null ) {
			win.clearTimeout( timer );
			timer = null;
		}
		root.classList.remove( 'ts-live--on', 'ts-live--connected' );
	}

	function start() {
		source = new win.EventSource( stream );
		root.classList.add( 'ts-live--on' );
		// The stream says when it is open: what is written from then on reaches the page.
		source.addEventListener( 'ready', () => {
			root.classList.add( 'ts-live--connected' );
		} );
		source.addEventListener( 'change', () => {
			if ( timer !== null ) {
				win.clearTimeout( timer );
			}
			timer = win.setTimeout( () => {
				timer = null;
				refresh();
			}, SETTLE );
		} );
	}

	input.addEventListener( 'change', () => {
		if ( input.checked ) {
			start();
		} else {
			stop();
			say( '' );
		}
	} );
	// A page restored from the browser's history may come back with the box checked.
	if ( input.checked ) {
		start();
	}
	if ( win.addEventListener ) {
		win.addEventListener( 'pagehide', stop );
	}
}

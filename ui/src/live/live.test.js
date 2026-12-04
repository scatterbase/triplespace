import { describe, it, expect, vi } from 'vitest';
import { initLive } from './live.js';

// Chapter 16 §4.4; 19 §5.3 (ADR 0020 A23): the Live updates switch subscribes the page to
// its own stream and puts the server's new rows in place when a change arrives.
describe( 'initLive', () => {
	const SWITCH = '<div class="ts-live" data-ts-live data-stream="/w/rest.php/triplespace/v0/activity/stream?kind=edit" data-updated="List updated at $1" hidden><span class="cdx-toggle-switch"><input id="ts-live-switch" class="cdx-toggle-switch__input" type="checkbox" role="switch"><span class="cdx-toggle-switch__switch"><span class="cdx-toggle-switch__switch__grip"></span></span><label for="ts-live-switch">Live updates</label></span> <span class="ts-live__status" role="status"></span></div>';

	/**
	 * A feed page with `n` rows.
	 *
	 * @param {number} n
	 * @return {string}
	 */
	function feed( n ) {
		const rows = Array.from( { length: n }, ( _, i ) => `<tr class="ts-change"><td>${ i }</td></tr>` ).join( '' );
		return `<html><body>${ SWITCH }<div data-ts-live-region><table><tbody>${ rows }</tbody></table></div></body></html>`;
	}

	class FakeSource {
		/** @param {string} url */
		constructor( url ) {
			this.url = url;
			this.closed = false;
			/** @type {Object<string, Function>} */
			this.listeners = {};
			FakeSource.made.push( this );
		}

		/**
		 * @param {string} name
		 * @param {Function} fn
		 */
		addEventListener( name, fn ) {
			this.listeners[ name ] = fn;
		}

		close() {
			this.closed = true;
		}
	}
	/** @type {FakeSource[]} */
	FakeSource.made = [];

	/**
	 * @param {number} rows what the page reads of itself
	 * @param {boolean} [withSource]
	 * @return {{ doc: Document, win: any, input: HTMLInputElement, root: HTMLElement }}
	 */
	function page( rows, withSource = true ) {
		FakeSource.made = [];
		const fetch = vi.fn( () => Promise.resolve( {
			ok: true,
			text: () => Promise.resolve( feed( rows ) )
		} ) );
		const win = {
			fetch,
			location: { href: '/wiki/Special:RecentChanges?limit=50' },
			setTimeout: ( /** @type {Function} */ fn ) => {
				fn();
				return 1;
			},
			clearTimeout: vi.fn(),
			DOMParser,
			EventSource: withSource ? FakeSource : undefined
		};
		const doc = document.implementation.createHTMLDocument( 't' );
		doc.body.innerHTML = feed( 1 ).replace( /<\/?(html|body)>/g, '' );
		initLive( doc, win );
		return {
			doc,
			win,
			input: /** @type {HTMLInputElement} */ ( doc.querySelector( 'input' ) ),
			root: /** @type {HTMLElement} */ ( doc.querySelector( '[data-ts-live]' ) )
		};
	}

	/**
	 * @param {HTMLInputElement} input
	 * @param {boolean} on
	 */
	function set( input, on ) {
		input.checked = on;
		input.dispatchEvent( new Event( 'change', { bubbles: true } ) );
	}
	const settle = () => new Promise( ( r ) => {
		setTimeout( r, 0 );
	} );

	it( 'shows the switch and subscribes only when it is on', () => {
		const { input, root } = page( 1 );
		expect( root.hidden ).toBe( false );
		expect( FakeSource.made.length ).toBe( 0 );
		set( input, true );
		expect( FakeSource.made.length ).toBe( 1 );
		expect( FakeSource.made[ 0 ].url ).toBe( '/w/rest.php/triplespace/v0/activity/stream?kind=edit' );
		expect( root.classList.contains( 'ts-live--on' ) ).toBe( true );
		expect( root.classList.contains( 'ts-live--connected' ) ).toBe( false );
		FakeSource.made[ 0 ].listeners.ready();
		expect( root.classList.contains( 'ts-live--connected' ) ).toBe( true );
	} );

	it( 'puts the new rows in place when a change arrives, and says so', async () => {
		const { doc, win, input } = page( 3 );
		set( input, true );
		FakeSource.made[ 0 ].listeners.change();
		await settle();
		expect( win.fetch ).toHaveBeenCalledWith( '/wiki/Special:RecentChanges?limit=50', expect.anything() );
		expect( doc.querySelectorAll( '[data-ts-live-region] .ts-change' ).length ).toBe( 3 );
		expect( doc.querySelector( '.ts-live__status' )?.textContent ).toMatch( /^List updated at \d\d:\d\d$/ );
		// The switch itself is outside the region and keeps its state.
		expect( input.checked ).toBe( true );
	} );

	it( 'closes the stream when switched off', async () => {
		const { doc, win, input, root } = page( 3 );
		set( input, true );
		const source = FakeSource.made[ 0 ];
		set( input, false );
		expect( source.closed ).toBe( true );
		expect( root.classList.contains( 'ts-live--on' ) ).toBe( false );
		// A change that was already on its way changes nothing.
		source.listeners.change();
		await settle();
		expect( doc.querySelectorAll( '[data-ts-live-region] .ts-change' ).length ).toBe( 1 );
		expect( win.fetch.mock.calls.length ).toBeLessThanOrEqual( 1 );
	} );

	it( 'stays hidden where the browser has no EventSource', () => {
		const { root } = page( 1, false );
		expect( root.hidden ).toBe( true );
	} );
} );

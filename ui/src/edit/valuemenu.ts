/**
 * A menu on each value of the page (ADR 0003 §4; docs/architecture/19 §4.4, §4.8), from
 * which its rank is set. The server draws every statement in an element whose ID is the
 * statement's, in whatever shape its group has; this script puts a button in each one,
 * in a group the reader may edit. The menu itself is made when the button is first
 * used, with the statement as the API then has it, so a page of many values pays for
 * the ones the reader opens.
 */

import { createApp } from 'vue';
import type { Api } from './api';
import { msg } from './data';
import type { EditData } from './data';
import { describe } from './describe';
import type { Statement } from './statements';
import ValueMenu from './ValueMenu.vue';

/** What the menu needs of the page's editing script. */
export interface ValueHooks {
	/** The entity as it is now, and its revision. */
	current: () => Promise<[ Record<string, unknown>, number ]>;
	/** The statements another source owns: what the source is called, by statement ID. */
	foreign: () => Promise<Record<string, string>>;
	/** Draws a group again after a save. */
	saved: ( property: string, near: Element ) => Promise<void>;
}

/**
 * Where a value's button goes in the element that draws it: the last cell of a table's
 * row, the value line of a statement, or the element itself.
 *
 * @param el The statement's element
 * @return The element the button is appended to
 */
function place( el: Element ): Element {
	if ( el.tagName === 'TR' ) {
		return el.lastElementChild ?? el;
	}
	return el.querySelector( ':scope > .ts-statement__value' ) ?? el;
}

/**
 * The value as the page shows it, for the button's name.
 *
 * @param el The statement's element
 * @return The text, shortened
 */
function shown( el: Element ): string {
	const main = el.querySelector( '.ts-statement__main' ) ?? el.firstElementChild ?? el;
	const text = ( main.textContent ?? '' ).replace( /\s+/g, ' ' ).trim();
	return text.length > 60 ? `${ text.slice( 0, 59 ) }…` : text;
}

/**
 * Opens a value's menu in place of its button.
 *
 * @param api The API client
 * @param data The edit data
 * @param hooks The page's editing script
 * @param host The element that holds the button
 * @param at The statement: its property, ID, element, and the names the button has
 * @param at.property Its property
 * @param at.id Its ID
 * @param at.el Its element
 * @param at.label The button's name
 * @param at.value The value as shown
 */
async function open(
	api: Api,
	data: EditData,
	hooks: ValueHooks,
	host: HTMLElement,
	at: { property: string; id: string; el: Element; label: string; value: string },
): Promise<void> {
	const [ [ entity ], foreign, facts ] = await Promise.all( [
		hooks.current(),
		hooks.foreign(),
		describe( api, data.lang, data.roles?.[ 'deprecation-reason' ] ?? [] ),
	] );
	const lastrevid = Number( entity.lastrevid ?? 0 );
	const claims = ( entity.claims ?? {} ) as Record<string, Statement[]>;
	const group = claims[ at.property ] ?? [];
	const statement = group.find( ( s ) => s.id === at.id );
	if ( !statement ) {
		// The value is gone since the page was drawn: draw the group as it is.
		await hooks.saved( at.property, at.el );
		return;
	}
	const app = createApp( ValueMenu, {
		data,
		api,
		statement,
		foreign: foreign[ at.id ],
		hasBest: group.some( ( s ) => s.rank === 'preferred' ),
		label: at.label,
		value: at.value,
		labels: facts.labels,
		datatypes: facts.datatypes,
		lastrevid,
		onSaved: async () => {
			app.unmount();
			await hooks.saved( at.property, at.el );
		},
	} );
	host.replaceChildren();
	app.mount( host );
}

/**
 * Puts a menu button in every value under `root` that the reader may edit.
 *
 * @param doc The document
 * @param api The API client
 * @param data The edit data
 * @param root Where to look
 * @param hooks The page's editing script
 */
export function wireValues(
	doc: Document, api: Api, data: EditData, root: ParentNode, hooks: ValueHooks,
): void {
	const selector = '[data-region^="statements/"]';
	const regions = [ ...root.querySelectorAll<HTMLElement>( selector ) ];
	if ( root instanceof HTMLElement && root.matches( selector ) ) {
		regions.push( root );
	}
	for ( const region of regions ) {
		// The server's own sign that the reader may edit this group.
		if ( !region.querySelector( 'button[data-ts-edit="group"]' ) ) {
			continue;
		}
		const property = ( region.dataset.region ?? '' ).slice( 'statements/'.length );
		const name = region.querySelector( '.ts-group__property a' )?.textContent?.trim() ?? property;
		for ( const el of region.querySelectorAll( '[id*="$"]' ) ) {
			if ( el.querySelector( '.ts-value-menu' ) ) {
				continue;
			}
			const value = shown( el );
			const label = msg( data, 'ts-edit-value-menu', name, value );
			const host = doc.createElement( 'span' );
			host.className = 'ts-value-menu';
			const button = doc.createElement( 'button' );
			button.type = 'button';
			button.className = 'cdx-button cdx-button--weight-quiet ts-value-menu__button';
			button.setAttribute( 'aria-label', label );
			button.setAttribute( 'aria-haspopup', 'menu' );
			button.textContent = '⋯';
			button.addEventListener( 'click', () => {
				button.disabled = true;
				open( api, data, hooks, host, { property, id: el.id, el, label, value } )
					.catch( () => {
						button.disabled = false;
					} );
			} );
			host.append( button );
			place( el ).append( host );
		}
	}
}

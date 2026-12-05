/**
 * The editing components (ADR 0034 §4; 0003 §8), loaded only on a page that has an
 * edit data block: a signed-in viewer on an entity they may edit. Each edit button the
 * server wrote is hidden until this script shows it, so a page without script offers
 * nothing it cannot do.
 *
 * - The term editor edits the label, description and aliases in the interface language,
 *   in one `wbeditentity` with `baserevid`; then the `terms` region is fetched again and
 *   swapped in, and the title updated.
 * - The group editor edits every value of one property, with ranks, qualifiers and
 *   sources, in one `wbeditentity`; then the tab holding the group (`statements` or
 *   `identifiers`) is swapped in whole, since the tab numbers its references across its
 *   groups (0003 §5) and a new one can renumber the groups after it.
 *   **Add statement** picks a property and opens its group editor; a new group that
 *   belongs on another tab is put before the button.
 * - Each value has a menu that sets its rank (`valuemenu.ts`).
 */

import { createApp } from 'vue';
import type { App } from 'vue';
import { Api } from './api';
import { readData } from './data';
import type { EditData } from './data';
import { refreshRegion } from './regions';
import { termsOf } from './terms';
import type { Terms } from './terms';
import TermsEditor from './TermsEditor.vue';
import GroupEditor from './GroupEditor.vue';
import PropertyPicker from './PropertyPicker.vue';
import { describe } from './describe';
import type { Snak } from './values';
import type { Statement } from './statements';
import { wireValues } from './valuemenu';

/**
 * The entity as it is now, and its revision.
 *
 * @param api The API client
 * @param data The edit data
 * @return The entity's JSON and its last revision ID
 */
async function current( api: Api, data: EditData ): Promise<[ Record<string, unknown>, number ]> {
	const body = await api.get( {
		action: 'wbgetentities',
		ids: data.id,
		props: 'info|labels|descriptions|aliases|claims',
		languages: data.lang,
	} );
	const entities = body.entities as Record<string, Record<string, unknown>>;
	const entity = entities[ data.id ] ?? {};
	return [ entity, Number( entity.lastrevid ?? 0 ) ];
}

/**
 * Puts a saved label in the page's heading and the document's title.
 *
 * @param doc The document
 * @param data The edit data
 * @param label The label, or empty for none
 */
function retitle( doc: Document, data: EditData, label: string ): void {
	const h1 = doc.querySelector( '.ts-page__title' );
	if ( h1 ) {
		h1.textContent = label || data.id;
		h1.removeAttribute( 'lang' );
		h1.removeAttribute( 'dir' );
	}
	const site = doc.title.split( ' – ' ).pop() ?? '';
	doc.title = `${ label ? `${ label } (${ data.id })` : data.id } – ${ site }`;
}

/**
 * Opens the term editor in place of the terms region.
 *
 * @param doc The document
 * @param api The API client
 * @param data The edit data
 */
async function editTerms( doc: Document, api: Api, data: EditData ): Promise<void> {
	const region = doc.querySelector<HTMLElement>( '[data-region="terms"]' );
	if ( !region ) {
		return;
	}
	const [ entity, lastrevid ] = await current( api, data );
	const host = doc.createElement( 'div' );
	region.after( host );
	region.hidden = true;
	let app: App | null = null;
	const close = async ( saved: Terms | null ): Promise<void> => {
		app?.unmount();
		host.remove();
		if ( saved ) {
			retitle( doc, data, saved.label );
			const fresh = await refreshRegion( doc, data, 'terms' );
			if ( fresh ) {
				wire( doc, api, data, fresh );
				fresh.querySelector<HTMLElement>( '[data-ts-edit="terms"]' )?.focus();
			}
		} else {
			region.hidden = false;
			region.querySelector<HTMLElement>( '[data-ts-edit="terms"]' )?.focus();
		}
	};
	app = createApp( TermsEditor, {
		data,
		api,
		initial: termsOf( entity, data.lang ),
		lastrevid,
		onSaved: ( t: Terms ) => close( t ),
		onCancel: () => close( null ),
		onRestart: async () => {
			await close( null );
			await editTerms( doc, api, data );
		},
	} );
	app.mount( host );
}

/**
 * The IDs a group's editor shows labels for: its property, its qualifiers' and sources'
 * properties, and the entities its values name, units included.
 *
 * @param property The group's property
 * @param statements Its statements
 * @param conceptBase The site's concept base
 * @return The IDs
 */
function shown( property: string, statements: Statement[], conceptBase: string ): string[] {
	const ids = [ property ];
	const snak = ( s: Snak ): void => {
		ids.push( s.property );
		const v = s.datavalue?.value as Record<string, unknown> | undefined;
		if ( s.datavalue?.type === 'wikibase-entityid' && v ) {
			ids.push( String( v.id ) );
		}
		if ( s.datavalue?.type === 'quantity' && v && String( v.unit ).startsWith( conceptBase ) ) {
			ids.push( String( v.unit ).slice( conceptBase.length ) );
		}
	};
	for ( const st of statements ) {
		snak( st.mainsnak );
		Object.values( st.qualifiers ?? {} ).flat().forEach( snak );
		( st.references ?? [] ).forEach( ( r ) => Object.values( r.snaks ).flat().forEach( snak ) );
	}
	return ids;
}

/**
 * The statements of the entity that another source owns and this wiki does not: each
 * one's ID with what its source is called. The provenance route says which graphs assert
 * each statement (docs/architecture/18 §3.2); one the local graph asserts too is this
 * wiki's. If the route does not answer, nothing is marked, and the API still refuses a
 * rewrite of such a statement.
 *
 * @param api The API client
 * @param data The edit data
 * @return The source's name by statement ID
 */
export async function foreignStatements(
	api: Api, data: EditData,
): Promise<Record<string, string>> {
	const out: Record<string, string> = {};
	let body: Record<string, unknown>;
	try {
		body = await api.rest( `entity/${ encodeURIComponent( data.id ) }/provenance`, {} );
	} catch {
		return out;
	}
	const statements = ( body.statements ?? {} ) as Record<string, { graphs?: string[] }>;
	const theirs = ( g: string ): boolean => g.startsWith( 'mirror/' ) || g.startsWith( 'source/' );
	for ( const [ id, { graphs = [] } ] of Object.entries( statements ) ) {
		if ( graphs.length > 0 && graphs.every( theirs ) ) {
			out[ id ] = graphs
				.map( ( g ) => data.sources?.[ g ] ?? g.replace( /^source\//, '' ) )
				.join( ', ' );
		}
	}
	return out;
}

/**
 * Opens a group's editor after `anchor`, hiding `region` (the group as drawn) while it
 * is open; for a new group, `region` is null and the saved group goes before `anchor`.
 *
 * @param doc The document
 * @param api The API client
 * @param data The edit data
 * @param property The group's property
 * @param anchor Where the editor goes
 * @param region The group's region, if the entity has one
 */
async function editGroup(
	doc: Document,
	api: Api,
	data: EditData,
	property: string,
	anchor: HTMLElement,
	region: HTMLElement | null,
): Promise<void> {
	const [ [ entity, lastrevid ], foreign ] = await Promise.all( [
		current( api, data ),
		foreignStatements( api, data ),
	] );
	const claims = ( entity.claims ?? {} ) as Record<string, Statement[]>;
	const statements = claims[ property ] ?? [];
	const facts = await describe( api, data.lang, [
		...shown( property, statements, data.conceptBase ),
		...( region?.dataset.columns ?? '' ).split( ' ' ).filter( ( p ) => p !== '' ),
		...( data.roles?.[ 'deprecation-reason' ] ?? [] ),
	] );
	const datatype = statements[ 0 ]?.mainsnak.datatype ?? facts.datatypes[ property ] ?? 'string';
	const host = doc.createElement( 'div' );
	anchor.after( host );
	if ( region ) {
		region.hidden = true;
	}
	let app: App | null = null;
	const close = async ( saved: boolean ): Promise<void> => {
		app?.unmount();
		host.remove();
		if ( region ) {
			region.hidden = false;
		}
		if ( !saved ) {
			( region ?? anchor ).querySelector<HTMLElement>( '[data-ts-edit]' )?.focus();
			return;
		}
		const fresh = await refreshGroup( doc, data, property, region ?? anchor );
		if ( fresh ) {
			wire( doc, api, data, fresh.root );
			fresh.group?.querySelector<HTMLElement>( '[data-ts-edit="group"]' )?.focus();
		}
	};
	app = createApp( GroupEditor, {
		data,
		api,
		conceptBase: data.conceptBase,
		property,
		propertyLabel: facts.labels[ property ] ?? property,
		datatype,
		statements,
		foreign,
		shape: region?.dataset.shape,
		columns: ( region?.dataset.columns ?? '' ).split( ' ' ).filter( ( p ) => p !== '' ),
		labels: facts.labels,
		datatypes: facts.datatypes,
		lastrevid,
		onSaved: () => close( true ),
		onCancel: () => close( false ),
		onRestart: async () => {
			await close( false );
			await editGroup( doc, api, data, property, anchor, region );
		},
	} );
	app.mount( host );
}

/** A tab swapped in after a save, and the saved group in it. */
interface Refreshed {
	/** What was swapped in, to wire. */
	root: Element;
	/** The group's region, where the page now has one. */
	group: Element | null;
}

/**
 * Swaps in the tab that holds a saved group, so that every group's footnote numbers and
 * the tab's references agree. A group the tab does not hold (a new identifier added
 * from the Statements tab) is fetched alone and put before **Add statement**.
 *
 * @param doc The document
 * @param data The edit data
 * @param property The group's property
 * @param near An element on the tab: the group's region or the button that opened it
 * @return What was swapped in, or null when the page reloads
 */
async function refreshGroup(
	doc: Document,
	data: EditData,
	property: string,
	near: Element,
): Promise<Refreshed | null> {
	const name = `statements/${ property }`;
	const selector = `[data-region="${ CSS.escape( name ) }"]`;
	const tab = near.closest<HTMLElement>( '[data-region="statements"], [data-region="identifiers"]' );
	if ( !tab?.dataset.region ) {
		const alone = await refreshRegion( doc, data, name, {
			place: ( el ) => ( near.closest( '.ts-edit-bar' ) ?? near ).before( el ),
		} );
		return alone && { root: alone, group: alone };
	}
	const root = await refreshRegion( doc, data, tab.dataset.region );
	if ( !root ) {
		return null;
	}
	let group = root.querySelector( selector );
	if ( !group ) {
		const bar = root.querySelector( '.ts-edit-bar--add' );
		group = await refreshRegion( doc, data, name, {
			place: ( el ) => ( bar ? bar.before( el ) : root.append( el ) ),
		} );
	}
	return { root, group };
}

/**
 * Opens the property search of **Add statement**; the chosen property's group editor
 * follows, or its existing group's editor where the entity already uses it.
 *
 * @param doc The document
 * @param api The API client
 * @param data The edit data
 * @param button The button
 */
function addStatement( doc: Document, api: Api, data: EditData, button: HTMLElement ): void {
	const host = doc.createElement( 'div' );
	button.after( host );
	button.hidden = true;
	const app = createApp( PropertyPicker, {
		data,
		api,
		action: button.textContent ?? '',
		onChosen: async ( property: string ) => {
			app.unmount();
			host.remove();
			button.hidden = false;
			const region = doc.querySelector<HTMLElement>( `[data-region="statements/${ CSS.escape( property ) }"]` );
			const anchor = region?.querySelector<HTMLElement>( '[data-ts-edit="group"]' ) ?? button;
			await editGroup( doc, api, data, property, region || anchor, region );
		},
	} );
	app.mount( host );
	host.querySelector<HTMLButtonElement>( 'button' )?.click();
}

/**
 * Shows the edit buttons under `root` and gives them their editors.
 *
 * @param doc The document
 * @param api The API client
 * @param data The edit data
 * @param root Where to look
 */
export function wire( doc: Document, api: Api, data: EditData, root: ParentNode ): void {
	const busy = ( b: HTMLButtonElement, work: () => Promise<void> ): void => {
		b.disabled = true;
		work().finally( () => {
			b.disabled = false;
		} );
	};
	for ( const b of root.querySelectorAll<HTMLButtonElement>( 'button[data-ts-edit]' ) ) {
		b.hidden = false;
		const kind = b.dataset.tsEdit;
		b.addEventListener( 'click', () => {
			if ( kind === 'terms' ) {
				busy( b, () => editTerms( doc, api, data ) );
			} else if ( kind === 'group' ) {
				const region = b.closest<HTMLElement>( '[data-region]' );
				busy( b, () => editGroup( doc, api, data, b.dataset.property ?? '', region ?? b, region ) );
			} else if ( kind === 'add-statement' ) {
				addStatement( doc, api, data, b );
			}
		} );
	}
	wireValues( doc, api, data, root, {
		current: () => current( api, data ),
		foreign: () => foreignStatements( api, data ),
		saved: async ( property, near ) => {
			const fresh = await refreshGroup( doc, data, property, near );
			if ( fresh ) {
				wire( doc, api, data, fresh.root );
			}
		},
	} );
}

const editData = readData( document );
if ( editData ) {
	wire( document, new Api(), editData, document );
}

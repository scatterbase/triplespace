/**
 * The grid components (ADR 0106 §1, §6, §7; 0045 §6, §7), loaded only on a page that has
 * a sheet data block: `Special:CreateManyEntities` and `Special:CreateEntitiesFromFile`
 * for a signed-in viewer, and a Table page the viewer may edit. Each page works without
 * this script, as a text box and as a drawn table.
 */

import { createApp } from 'vue';
import { Api } from '../edit/api';
import CreateGrid from './CreateGrid.vue';
import FileStep from './FileStep.vue';
import TableEditor from './TableEditor.vue';
import { msg, readSheetData } from './data';

/**
 * Codex's edit icon, a pencil, for the table's edit button.
 *
 * @return The icon
 */
function pencil(): SVGSVGElement {
	const ns = 'http://www.w3.org/2000/svg';
	const svg = document.createElementNS( ns, 'svg' );
	svg.setAttribute( 'class', 'ts-edit__icon' );
	svg.setAttribute( 'width', '20' );
	svg.setAttribute( 'height', '20' );
	svg.setAttribute( 'viewBox', '0 0 20 20' );
	svg.setAttribute( 'aria-hidden', 'true' );
	svg.setAttribute( 'focusable', 'false' );
	const path = document.createElementNS( ns, 'path' );
	path.setAttribute( 'd', 'm16.77 8 1.94-2a1 1 0 000-1.41l-3.34-3.3a1 1 0 00-1.41 0L12 3.23zM1 14.25V19h4.75l9.96-9.96-4.75-4.75z' );
	svg.append( path );
	return svg;
}

const data = readSheetData( document );
if ( data && data.page === 'create' ) {
	const form = document.querySelector<HTMLFormElement>( '.ts-createentities__form' );
	const area = form?.elements.namedItem( 'rows' ) as HTMLTextAreaElement | null;
	if ( form && area ) {
		const host = document.createElement( 'div' );
		( area.closest( '.cdx-field' ) ?? area ).before( host );
		// The lists of statements and of the reference stand where their text boxes do.
		const beside = ( name: string ): HTMLElement | undefined => {
			const box = form.elements.namedItem( name ) as HTMLTextAreaElement | null;
			if ( !box ) {
				return undefined;
			}
			const at = document.createElement( 'div' );
			( box.closest( '.cdx-field' ) ?? box ).before( at );
			return at;
		};
		createApp( CreateGrid, {
			data,
			api: new Api(),
			form,
			sharedHost: beside( 'shared' ),
			referenceHost: beside( 'reference' ),
		} ).mount( host );
	}
} else if ( data && data.page === 'file' ) {
	const form = document.querySelector<HTMLFormElement>( '.ts-createfrom__form' );
	if ( form ) {
		const host = document.createElement( 'div' );
		form.after( host );
		createApp( FileStep, { data, api: new Api(), form } ).mount( host );
	}
} else if ( data && data.page === 'table' ) {
	const grid = document.querySelector<HTMLElement>( '.ts-table' );
	if ( grid ) {
		const button = document.createElement( 'button' );
		button.type = 'button';
		button.className = 'cdx-button cdx-button--icon-only ts-table__edit';
		const label = msg( data, 'ts-sheet-edit-table' );
		button.setAttribute( 'aria-label', label );
		button.title = label;
		button.append( pencil() );
		const host = document.createElement( 'div' );
		grid.before( button, host );
		button.addEventListener( 'click', () => {
			button.hidden = true;
			grid.hidden = true;
			const app = createApp( TableEditor, {
				data,
				api: new Api(),
				onCancel: () => {
					app.unmount();
					button.hidden = false;
					grid.hidden = false;
					button.focus();
				},
				onSaved: () => window.location.reload(),
			} );
			app.mount( host );
		} );
	}
}

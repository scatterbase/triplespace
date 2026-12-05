/**
 * A statement group as the group editor holds it, and the `wbeditentity` claims that
 * save it in one revision (ADR 0003 §8). Every statement of the group is sent, in order,
 * changed or not, so the group keeps its order; removed ones are sent with `remove`.
 */

import { emptyForm, formOf, isInvalid, kindOf, snakOf } from './values';
import type { Form, Snak } from './values';

/** A reference's Wikibase JSON. */
export interface Reference {
	hash?: string;
	snaks: Record<string, Snak[]>;
	'snaks-order'?: string[];
}

/** A statement's Wikibase JSON. */
export interface Statement {
	id?: string;
	type?: string;
	mainsnak: Snak;
	rank: 'preferred' | 'normal' | 'deprecated';
	qualifiers?: Record<string, Snak[]>;
	'qualifiers-order'?: string[];
	references?: Reference[];
}

/** One snak in the editor: a property, its data type, the form, and where it came from. */
export interface SnakRow {
	property: string;
	datatype: string;
	form: Form;
	original?: Snak;
	/**
	 * A cell the editor offered and nobody has to fill: a column's cell, a deprecated
	 * value's reason. Left empty, it is not saved.
	 */
	optional?: boolean;
	/** What the editor put in the cell itself: a value carried over, the next ordinal. */
	prefilled?: Form;
	/** Whether the cell is a deprecated value's reason. */
	reason?: boolean;
}

/** One reference in the editor. */
export interface ReferenceRow {
	snaks: SnakRow[];
	original?: Reference;
}

/** One statement in the editor. */
export interface StatementRow {
	key: string;
	id?: string;
	main: SnakRow;
	rank: Statement[ 'rank' ];
	qualifiers: SnakRow[];
	references: ReferenceRow[];
	removed: boolean;
	original?: Statement;
	/**
	 * On a new row, the reference every other value cites, attached when the row is
	 * saved unless "Same as the other values" is unchecked (ADR 0003 §8).
	 */
	shared?: Reference;
	/** Whether the row's qualifiers and sources are shown, in the grid layout. */
	open?: boolean;
	/**
	 * On a statement a mirror or an entity source owns, and the local graph does not:
	 * what the source is called. Such a statement is corrected or replaced here, never
	 * rewritten (docs/architecture/18 §2.5).
	 */
	foreign?: string;
}

/** A column of the group: a qualifier's property and its data type. */
export interface Column {
	property: string;
	datatype: string;
}

/** What the editor needs to know of the site. */
export interface Context {
	conceptBase: string;
	datatypes: Record<string, string>;
}

let counter = 0;

/**
 * A fresh key for a row the editor adds.
 *
 * @return The key
 */
export function freshKey(): string {
	counter++;
	return `new-${ counter }`;
}

function snakRow( snak: Snak, cx: Context ): SnakRow {
	return {
		property: snak.property,
		datatype: snak.datatype ?? cx.datatypes[ snak.property ] ?? 'string',
		form: formOf( snak, cx.conceptBase ),
		original: snak,
	};
}

function grouped( snaks: Record<string, Snak[]> | undefined, order: string[] | undefined ): Snak[] {
	if ( !snaks ) {
		return [];
	}
	const rest = Object.keys( snaks ).filter( ( k ) => !order?.includes( k ) );
	const keys = [ ...( order ?? [] ), ...rest ];
	return keys.flatMap( ( k ) => snaks[ k ] ?? [] );
}

/**
 * A statement's editor row.
 *
 * @param s The statement
 * @param cx The context
 * @return The row
 */
export function rowOf( s: Statement, cx: Context ): StatementRow {
	return {
		key: s.id ?? freshKey(),
		id: s.id,
		main: snakRow( s.mainsnak, cx ),
		rank: s.rank,
		qualifiers: grouped( s.qualifiers, s[ 'qualifiers-order' ] ).map( ( q ) => snakRow( q, cx ) ),
		references: ( s.references ?? [] ).map( ( r ) => ( {
			snaks: grouped( r.snaks, r[ 'snaks-order' ] ).map( ( q ) => snakRow( q, cx ) ),
			original: r,
		} ) ),
		removed: false,
		original: s,
	};
}

/**
 * A new, empty row for a property.
 *
 * @param property The property
 * @param datatype Its data type
 * @return The row
 */
export function newRow( property: string, datatype: string ): StatementRow {
	return {
		key: freshKey(),
		main: { property, datatype, form: emptyForm() },
		rank: 'normal',
		qualifiers: [],
		references: [],
		removed: false,
	};
}

/**
 * A new snak row for a property.
 *
 * @param property The property
 * @param datatype Its data type
 * @return The row
 */
export function newSnak( property: string, datatype: string ): SnakRow {
	return { property, datatype, form: emptyForm() };
}

/** A row the editor cannot save, and why. */
export interface RowProblem {
	key: string;
	problem: string;
}

/**
 * Whether a form holds nothing: a value asked for and no field filled in.
 *
 * @param form The form
 * @return Whether it is empty
 */
export function isEmptyForm( form: Form ): boolean {
	return JSON.stringify( form ) === JSON.stringify( emptyForm() );
}

/**
 * Whether a cell is one the editor offered and nobody filled in, which is not saved.
 *
 * @param r The cell
 * @return Whether to leave it out
 */
export function isUnfilled( r: SnakRow ): boolean {
	return r.optional === true && r.original === undefined && isEmptyForm( r.form );
}

function snakOfRow( r: SnakRow, cx: Context ): Snak | string {
	const s = snakOf( r.form, r.property, r.datatype, cx.conceptBase, r.original );
	return isInvalid( s ) ? s.problem : s;
}

function group( snaks: Snak[] ): [ Record<string, Snak[]>, string[] ] {
	const out: Record<string, Snak[]> = {};
	const order: string[] = [];
	for ( const s of snaks ) {
		if ( !out[ s.property ] ) {
			out[ s.property ] = [];
			order.push( s.property );
		}
		out[ s.property ].push( s );
	}
	return [ out, order ];
}

function unchangedSnaks( rows: SnakRow[], built: Snak[] ): boolean {
	return rows.every( ( r, i ) => r.original !== undefined && built[ i ] === r.original );
}

/**
 * The statement a row describes: the original where nothing changed.
 *
 * @param row The row
 * @param cx The context
 * @return The statement, or the first problem
 */
export function statementOf( row: StatementRow, cx: Context ): Statement | RowProblem {
	const main = snakOfRow( row.main, cx );
	if ( typeof main === 'string' ) {
		return { key: row.key, problem: main };
	}
	const qualifiers: Snak[] = [];
	const kept = row.qualifiers.filter( ( qr ) => !isUnfilled( qr ) );
	for ( const qr of kept ) {
		const built = snakOfRow( qr, cx );
		if ( typeof built === 'string' ) {
			return { key: row.key, problem: built };
		}
		qualifiers.push( built );
	}
	const references: Reference[] = [];
	for ( const r of row.references ) {
		const snaks: Snak[] = [];
		for ( const sr of r.snaks ) {
			const built = snakOfRow( sr, cx );
			if ( typeof built === 'string' ) {
				return { key: row.key, problem: built };
			}
			snaks.push( built );
		}
		if ( snaks.length === 0 ) {
			continue;
		}
		const sameAsBefore = r.original &&
			grouped( r.original.snaks, r.original[ 'snaks-order' ] ).length === snaks.length &&
			unchangedSnaks( r.snaks, snaks );
		if ( sameAsBefore && r.original ) {
			references.push( r.original );
		} else {
			const [ g, snakOrder ] = group( snaks );
			references.push( { snaks: g, 'snaks-order': snakOrder } );
		}
	}
	if ( row.shared && !row.original ) {
		references.push( row.shared );
	}
	const o = row.original;
	const unchanged = o !== undefined && main === o.mainsnak && row.rank === o.rank &&
		qualifiers.length === grouped( o.qualifiers, o[ 'qualifiers-order' ] ).length &&
		unchangedSnaks( kept, qualifiers ) &&
		references.length === ( o.references ?? [] ).length &&
		references.every( ( r, i ) => r === ( o.references ?? [] )[ i ] );
	if ( unchanged && o ) {
		return o;
	}
	const [ q, order ] = group( qualifiers );
	const s: Statement = { type: 'statement', mainsnak: main, rank: row.rank };
	if ( row.id ) {
		s.id = row.id;
	}
	if ( qualifiers.length > 0 ) {
		s.qualifiers = q;
		s[ 'qualifiers-order' ] = order;
	}
	if ( references.length > 0 ) {
		s.references = references;
	}
	return s;
}

/**
 * What saving does to a row whose statement another source owns (docs/architecture/18
 * §2.5; 19 §4.7): nothing; `rank`, a correction of its rank here; `replace`, which hides
 * it here and adds the row as a statement of this wiki's own; or `hide`, for a removed
 * row.
 *
 * @param row The row
 * @param cx The context
 * @return What saving does, or null for a row that is not another source's or cannot
 * be built yet
 */
export function foreignChange(
	row: StatementRow,
	cx: Context,
): 'none' | 'rank' | 'replace' | 'hide' | null {
	const o = row.original;
	if ( row.foreign === undefined || !o ) {
		return null;
	}
	if ( row.removed ) {
		return 'hide';
	}
	const content = statementOf( { ...row, rank: o.rank }, cx );
	if ( 'problem' in content ) {
		return null;
	}
	if ( content !== o ) {
		return 'replace';
	}
	return row.rank === o.rank ? 'none' : 'rank';
}

/**
 * The `claims` of the `wbeditentity` that saves a group, in order: every statement,
 * and `remove` for the removed ones. A new row left empty is dropped. A changed value
 * that another source owns is replaced: removed, which hides it here, and added without
 * its ID, as a statement of this wiki's own; a change to its rank alone keeps its ID,
 * and the API writes a correction.
 *
 * @param rows The rows
 * @param cx The context
 * @return The claims and whether anything changed, or the first problem
 */
export function claimsEdit(
	rows: StatementRow[],
	cx: Context,
): { claims: unknown[]; changed: boolean } | RowProblem {
	const claims: unknown[] = [];
	let changed = false;
	for ( const row of rows ) {
		if ( row.removed ) {
			if ( row.id ) {
				claims.push( { id: row.id, remove: '' } );
				changed = true;
			}
			continue;
		}
		// A new row is dropped while its value is empty and nothing was typed beside it;
		// cells the editor filled in itself (a value carried over, the next ordinal) do
		// not count.
		const same = ( a: Form, b: Form | undefined ): boolean => b !== undefined &&
			JSON.stringify( a ) === JSON.stringify( b );
		const untouched = ( q: SnakRow ): boolean => q.optional === true &&
			( isEmptyForm( q.form ) || same( q.form, q.prefilled ) );
		const pristine = !row.original && isEmptyForm( row.main.form ) &&
			row.qualifiers.every( untouched ) && row.references.length === 0;
		if ( pristine ) {
			continue;
		}
		const s = statementOf( row, cx );
		if ( 'problem' in s ) {
			return s;
		}
		if ( s !== row.original ) {
			changed = true;
		}
		const foreign = foreignChange( row, cx );
		if ( foreign === 'rank' && row.original ) {
			claims.push( { ...row.original, rank: row.rank } );
		} else if ( foreign === 'replace' ) {
			const { id, ...own } = s;
			claims.push( { id, remove: '' }, own );
		} else {
			claims.push( s );
		}
	}
	return { claims, changed };
}

// ---------------------------------------------------------------------------------------
// The group's shape in the editor (ADR 0003 §8): its columns, the row "Add value"
// predicts, and rows pasted from a spreadsheet.
// ---------------------------------------------------------------------------------------

/** The roles the editor reads from the role map (`siteinfo`'s `roles`; 06 §1.4). */
export type RoleMap = Record<string, string[]>;

/**
 * The reference every current value of a group cites, if two or more values do and all
 * agree: what "Same as the other values" attaches to a new value.
 *
 * @param statements The group's statements
 * @return The reference, or null
 */
export function sharedReference( statements: Statement[] ): Reference | null {
	const current = statements.filter( ( s ) => s.rank !== 'deprecated' );
	if ( current.length < 2 ) {
		return null;
	}
	for ( const candidate of current[ 0 ].references ?? [] ) {
		const cites = ( s: Statement ): boolean => ( s.references ?? [] )
			.some( ( r ) => r.hash === candidate.hash );
		if ( candidate.hash && current.every( cites ) ) {
			return candidate;
		}
	}
	return null;
}

/**
 * Gives a row an empty, optional cell for every column it has no qualifier for.
 *
 * @param row The row
 * @param columns The group's columns
 */
export function fillColumns( row: StatementRow, columns: Column[] ): void {
	for ( const c of columns ) {
		if ( !row.qualifiers.some( ( q ) => q.property === c.property ) ) {
			row.qualifiers.push( { ...newSnak( c.property, c.datatype ), optional: true } );
		}
	}
}

/**
 * The row "Add value" adds (ADR 0003 §8): a cell for each column, the first column
 * carrying over what the row above has, a `series-ordinal` column holding the next
 * number instead, and the reference the other values share.
 *
 * @param property The group's property
 * @param datatype Its data type
 * @param rows The rows the editor holds, in order
 * @param columns The group's columns
 * @param roles The role map
 * @param shared The reference every other value cites, if any
 * @return The row
 */
export function predictedRow(
	property: string,
	datatype: string,
	rows: StatementRow[],
	columns: Column[],
	roles: RoleMap,
	shared: Reference | null,
): StatementRow {
	const row = newRow( property, datatype );
	const above = [ ...rows ].reverse().find( ( r ) => !r.removed );
	const ordinals = roles[ 'series-ordinal' ] ?? [];
	columns.forEach( ( c, i ) => {
		const cell: SnakRow = { ...newSnak( c.property, c.datatype ), optional: true };
		const from = above?.qualifiers.find( ( q ) => q.property === c.property );
		if ( from && ordinals.includes( c.property ) ) {
			const last = Math.max( ...rows.filter( ( r ) => !r.removed )
				.flatMap( ( r ) => r.qualifiers )
				.filter( ( q ) => q.property === c.property )
				.map( ( q ) => Number( q.form.text ) )
				.filter( ( n ) => Number.isInteger( n ) ) );
			if ( Number.isFinite( last ) ) {
				cell.form.text = String( last + 1 );
			}
		} else if ( from && i === 0 ) {
			cell.form = { ...from.form };
		}
		cell.prefilled = { ...cell.form };
		row.qualifiers.push( cell );
	} );
	if ( shared ) {
		row.shared = shared;
	}
	return row;
}

/**
 * Rows pasted from a spreadsheet: lines of cells separated by tabs. Blank lines are
 * dropped; a cell keeps its inner spaces.
 *
 * @param text The pasted text
 * @return The rows of cells
 */
export function pastedRows( text: string ): string[][] {
	return text.split( /\r\n|\n|\r/ )
		.filter( ( line ) => line.trim() !== '' )
		.map( ( line ) => line.split( '\t' ).map( ( cell ) => cell.trim() ) );
}

/**
 * The form a pasted cell fills in, by the column's data type. An entity is its ID here;
 * a label is looked up by the caller, which has the API.
 *
 * - a quantity is its amount, then optionally a unit's ID: `12.5` or `12.5 Q11573`;
 * - a monolingual text is `text@lang`, or the text alone in `lang`;
 * - a coordinate is `latitude, longitude` in decimal degrees;
 * - a time is `1952-03-11`, `1952-03` or `1952`;
 * - `somevalue` and `novalue` are "unknown value" and "no value".
 *
 * @param text The cell
 * @param datatype The column's data type
 * @param lang The language of a monolingual text that names none
 * @return The form, or null for a data type the editor cannot write
 */
export function formOfText( text: string, datatype: string, lang: string ): Form | null {
	const f = emptyForm();
	if ( text === 'somevalue' || text === 'novalue' ) {
		f.snaktype = text;
		return f;
	}
	switch ( kindOf( datatype ) ) {
		case 'text':
		case 'keyed':
		case 'time':
			f.text = text;
			return f;
		case 'entity':
			f.id = text;
			return f;
		case 'monolingual': {
			const at = text.lastIndexOf( '@' );
			const tagged = at > 0 && /^[a-z]{2,3}(-[a-z0-9]+)*$/i.test( text.slice( at + 1 ) );
			f.text = tagged ? text.slice( 0, at ) : text;
			f.lang = tagged ? text.slice( at + 1 ) : lang;
			return f;
		}
		case 'quantity': {
			const [ amount, unit ] = text.split( /\s+/, 2 );
			f.amount = amount.replace( /,(?=\d{3}\b)/g, '' );
			f.unit = unit ?? '';
			return f;
		}
		case 'coordinate': {
			const [ lat, lon ] = text.split( /\s*[,;]\s*|\s+/ );
			f.lat = lat ?? '';
			f.lon = lon ?? '';
			return f;
		}
		default:
			return null;
	}
}

/**
 * Keeps a row's reason in step with its rank (ADR 0003 §4): a deprecated value has a
 * cell for its reason, the `deprecation-reason` qualifier, which is optional; a value
 * that is no longer deprecated loses a reason the editor added and nobody saved.
 *
 * @param row The row
 * @param reason The property that plays `deprecation-reason` here, if one does
 * @param reasons Every property that plays it
 */
export function syncReason( row: StatementRow, reason: Column | null, reasons: string[] ): void {
	if ( row.rank === 'deprecated' ) {
		if ( reason && !row.qualifiers.some( ( q ) => reasons.includes( q.property ) ) ) {
			row.qualifiers.push( {
				property: reason.property,
				datatype: reason.datatype,
				form: emptyForm(),
				optional: true,
				reason: true,
			} );
		}
		return;
	}
	for ( let i = row.qualifiers.length - 1; i >= 0; i-- ) {
		const q = row.qualifiers[ i ];
		if ( q.reason && !q.original ) {
			row.qualifiers.splice( i, 1 );
		}
	}
}

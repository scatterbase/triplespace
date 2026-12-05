// The group editor's shape (ADR 0003 §8; docs/architecture/19 §4.7): the
// row "Add value" predicts, pasted rows, and a deprecated value's reason (0003 §4).
import { describe, expect, it } from 'vitest';
import {
	claimsEdit, fillColumns, foreignChange, formOfText, pastedRows, predictedRow, rowOf,
	sharedReference, syncReason,
} from './statements';
import type { Reference, Statement } from './statements';

const cx = {
	conceptBase: 'https://example.org/entity/',
	datatypes: { P3: 'quantity', P9: 'time', P12: 'string', P2: 'wikibase-item' },
};

function snak( property: string, datatype: string, value: unknown, type: string ): unknown {
	return { snaktype: 'value', property, datatype, datavalue: { value, type } };
}

const time = ( year: number ): unknown => snak( 'P9', 'time', {
	time: `+${ year }-00-00T00:00:00Z`,
	timezone: 0,
	before: 0,
	after: 0,
	precision: 9,
	calendarmodel: 'http://www.wikidata.org/entity/Q1985727',
}, 'time' );

const source = { hash: 'abc', snaks: { P12: [ snak( 'P12', 'string', 'Census', 'string' ) ] }, 'snaks-order': [ 'P12' ] } as unknown as Reference;

function population( id: string, amount: string, year: number, extra: object = {} ): Statement {
	return {
		id,
		type: 'statement',
		rank: 'normal',
		mainsnak: snak( 'P3', 'quantity', { amount, unit: '1' }, 'quantity' ),
		qualifiers: { P9: [ time( year ) ] },
		'qualifiers-order': [ 'P9' ],
		references: [ source ],
		...extra,
	} as unknown as Statement;
}

const group = [ population( 'Q1$a', '+100', 2001 ), population( 'Q1$b', '+120', 2011 ) ];
const columns = [ { property: 'P9', datatype: 'time' } ];

describe( 'columns', () => {
	it( 'give every row a cell, which is not saved while empty', () => {
		const bare = population( 'Q1$d', '+1', 1, { qualifiers: {}, 'qualifiers-order': [] } );
		const row = rowOf( bare, cx );
		fillColumns( row, columns );
		expect( row.qualifiers.map( ( q ) => q.property ) ).toEqual( [ 'P9' ] );
		expect( claimsEdit( [ row ], cx ) ).toMatchObject( { changed: false } );
	} );
} );

describe( 'the row Add value predicts', () => {
	const rows = group.map( ( s ) => rowOf( s, cx ) );

	it( 'has a cell per column, the first carried over, and the shared source', () => {
		expect( sharedReference( group ) ).toEqual( source );
		const row = predictedRow( 'P3', 'quantity', rows, columns, {}, source );
		expect( row.qualifiers[ 0 ].form.text ).toBe( rows[ 1 ].qualifiers[ 0 ].form.text );
		expect( row.shared ).toEqual( source );
		// Untouched, the prediction is not a value.
		expect( claimsEdit( [ ...rows, row ], cx ) ).toMatchObject( { changed: false } );
		row.main.form.amount = '130';
		const edit = claimsEdit( [ ...rows, row ], cx ) as { claims: Statement[] };
		expect( edit.claims ).toHaveLength( 3 );
		expect( edit.claims[ 2 ].qualifiers ).toHaveProperty( 'P9' );
		expect( edit.claims[ 2 ].references ).toHaveLength( 1 );
	} );

	it( 'counts a series ordinal on', () => {
		const ordinal = [ { property: 'P12', datatype: 'string' } ];
		const numbered = [ '1', '2' ].map( ( n, i ) => rowOf( population( `Q1$n${ i }`, '+1', 2000, {
			qualifiers: { P12: [ snak( 'P12', 'string', n, 'string' ) ] },
			'qualifiers-order': [ 'P12' ],
		} ), cx ) );
		const row = predictedRow( 'P3', 'quantity', numbered, ordinal, { 'series-ordinal': [ 'P12' ] }, null );
		expect( row.qualifiers[ 0 ].form.text ).toBe( '3' );
		expect( row.shared ).toBeUndefined();
	} );

	it( 'shares no source that the values do not all cite', () => {
		expect( sharedReference( [ group[ 0 ] ] ) ).toBeNull();
		expect( sharedReference( [ group[ 0 ], population( 'Q1$e', '+1', 1, { references: [] } ) ] ) ).toBeNull();
	} );
} );

describe( 'pasted rows', () => {
	it( 'are lines of tab-separated cells', () => {
		expect( pastedRows( '100\t2001\r\n\n 120 \t2011\n' ) ).toEqual( [ [ '100', '2001' ], [ '120', '2011' ] ] );
	} );

	it( 'fill a form by the data type of the column', () => {
		expect( formOfText( '1,234.5 Q5', 'quantity', 'en' ) ).toMatchObject( { amount: '1234.5', unit: 'Q5' } );
		expect( formOfText( 'Wien@de', 'monolingualtext', 'en' ) ).toMatchObject( { text: 'Wien', lang: 'de' } );
		expect( formOfText( 'Vienna', 'monolingualtext', 'en' ) ).toMatchObject( { text: 'Vienna', lang: 'en' } );
		expect( formOfText( '48.2, 16.37', 'globe-coordinate', 'en' ) ).toMatchObject( { lat: '48.2', lon: '16.37' } );
		expect( formOfText( 'novalue', 'time', 'en' ) ).toMatchObject( { snaktype: 'novalue' } );
		expect( formOfText( 'x', 'made-up', 'en' ) ).toBeNull();
	} );
} );

describe( 'a deprecated value', () => {
	const reason = { property: 'P2', datatype: 'wikibase-item' };

	it( 'has a cell for its reason, which is optional', () => {
		const row = rowOf( group[ 0 ], cx );
		row.rank = 'deprecated';
		syncReason( row, reason, [ 'P2' ] );
		expect( row.qualifiers.map( ( q ) => q.property ) ).toEqual( [ 'P9', 'P2' ] );
		const edit = claimsEdit( [ row ], cx ) as { claims: Statement[] };
		expect( edit.claims[ 0 ].rank ).toBe( 'deprecated' );
		expect( edit.claims[ 0 ].qualifiers ).not.toHaveProperty( 'P2' );
	} );

	it( 'loses an unsaved reason when it is no longer deprecated', () => {
		const row = rowOf( group[ 0 ], cx );
		row.rank = 'deprecated';
		syncReason( row, reason, [ 'P2' ] );
		row.rank = 'normal';
		syncReason( row, reason, [ 'P2' ] );
		expect( row.qualifiers.map( ( q ) => q.property ) ).toEqual( [ 'P9' ] );
	} );

	it( 'is asked for none where no property plays the role', () => {
		const row = rowOf( group[ 0 ], cx );
		row.rank = 'deprecated';
		syncReason( row, null, [] );
		expect( row.qualifiers ).toHaveLength( 1 );
	} );
} );

describe( 'a value another source owns', () => {
	// docs/architecture/18 §2.5; 19 §4.7 (0084 §3).
	const theirs = (): ReturnType<typeof rowOf> => ( {
		...rowOf( group[ 0 ], cx ), foreign: 'Wikidata',
	} );

	it( 'is sent as it is while nothing changes', () => {
		const row = theirs();
		expect( foreignChange( row, cx ) ).toBe( 'none' );
		expect( claimsEdit( [ row ], cx ) ).toEqual( { claims: [ group[ 0 ] ], changed: false } );
	} );

	it( 'keeps its ID and everything but its rank when its rank is corrected', () => {
		const row = theirs();
		row.rank = 'preferred';
		expect( foreignChange( row, cx ) ).toBe( 'rank' );
		expect( claimsEdit( [ row ], cx ) ).toEqual( {
			claims: [ { ...group[ 0 ], rank: 'preferred' } ], changed: true,
		} );
	} );

	it( 'is replaced when its value changes: removed, and added without its ID', () => {
		const row = theirs();
		row.main.form.amount = '7';
		expect( foreignChange( row, cx ) ).toBe( 'replace' );
		const edit = claimsEdit( [ row ], cx ) as { claims: Statement[]; changed: boolean };
		expect( edit.changed ).toBe( true );
		expect( edit.claims[ 0 ] ).toEqual( { id: group[ 0 ].id, remove: '' } );
		expect( edit.claims[ 1 ].id ).toBeUndefined();
		expect( edit.claims[ 1 ].mainsnak.datavalue?.value ).toMatchObject( { amount: '+7' } );
		expect( edit.claims[ 1 ].qualifiers ).toEqual( group[ 0 ].qualifiers );
	} );

	it( 'is hidden when it is removed', () => {
		const row = theirs();
		row.removed = true;
		expect( foreignChange( row, cx ) ).toBe( 'hide' );
		expect( claimsEdit( [ row ], cx ) ).toEqual( {
			claims: [ { id: group[ 0 ].id, remove: '' } ], changed: true,
		} );
	} );

	it( 'is rewritten in place when this wiki asserts it too', () => {
		const row = rowOf( group[ 0 ], cx );
		row.main.form.amount = '7';
		expect( foreignChange( row, cx ) ).toBeNull();
		const edit = claimsEdit( [ row ], cx ) as { claims: Statement[] };
		expect( edit.claims ).toHaveLength( 1 );
		expect( edit.claims[ 0 ].id ).toBe( group[ 0 ].id );
	} );
} );

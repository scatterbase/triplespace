import { describe, expect, it } from 'vitest';
import { namedHit, typedId } from './typed';

describe( 'typedId', () => {
	it( 'takes local and prefixed item and property IDs typed in full', () => {
		expect( typedId( 'P2' ) ).toBe( 'P2' );
		expect( typedId( ' Q42 ' ) ).toBe( 'Q42' );
		expect( typedId( 'WDP854' ) ).toBe( 'WDP854' );
		expect( typedId( 'WDQ27' ) ).toBe( 'WDQ27' );
	} );

	it( 'leaves labels, partial IDs and other entity types alone', () => {
		expect( typedId( 'reference URL' ) ).toBeNull();
		expect( typedId( 'P' ) ).toBeNull();
		expect( typedId( 'WDP' ) ).toBeNull();
		expect( typedId( 'p31' ) ).toBeNull();
		expect( typedId( 'L5' ) ).toBeNull();
		expect( typedId( '' ) ).toBeNull();
	} );
} );

// 0106 A14 (21 §6.7): a label typed in full names its entity without a pick.
describe( 'namedHit', () => {
	const hits = [
		{ id: 'WDQ23016831', label: 'FamilySearch Research Wiki' },
		{ id: 'WDQ3066228', label: 'FamilySearch' },
		{ id: 'Q7', label: 'Parish registers' },
		{ id: 'Q8', label: 'parish registers' },
	];

	it( 'takes the one hit whose label is the text, ignoring case and outer space', () => {
		expect( namedHit( 'FamilySearch Research Wiki', hits )?.id ).toBe( 'WDQ23016831' );
		expect( namedHit( ' familysearch ', hits )?.id ).toBe( 'WDQ3066228' );
	} );

	it( 'takes nothing for part of a label, a label two hits share, or no text', () => {
		expect( namedHit( 'FamilySearch Research', hits ) ).toBeNull();
		expect( namedHit( 'Parish registers', hits ) ).toBeNull();
		expect( namedHit( '', hits ) ).toBeNull();
		expect( namedHit( 'FamilySearch', [] ) ).toBeNull();
	} );
} );

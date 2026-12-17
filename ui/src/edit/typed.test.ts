import { describe, expect, it } from 'vitest';
import { typedId } from './typed';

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

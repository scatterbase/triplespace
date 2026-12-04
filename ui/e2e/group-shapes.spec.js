// The group editor keeps a group's shape (ADR 0003 §8 (A24); docs/architecture/19 §4.7): a
// Table is edited as a grid, "Add value" predicts the row, "Paste rows" adds rows from a
// spreadsheet, and a value marked deprecated is asked for its reason (0003 §4), written
// with the property the role map binds to `deprecation-reason` (here P12, "note").
import { test, expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';

test.use( { javaScriptEnabled: true } );

const violations = ( axe ) => axe.violations
	.map( ( v ) => `${ v.id }: ${ v.nodes.map( ( n ) => n.html ).join( ' | ' ) }` );

const year = ( y ) => ( {
	snaktype: 'value',
	property: 'P9',
	datavalue: {
		type: 'time',
		value: {
			time: `+${ y }-00-00T00:00:00Z`,
			timezone: 0,
			before: 0,
			after: 0,
			precision: 9,
			calendarmodel: 'http://www.wikidata.org/entity/Q1985727'
		}
	}
} );

const population = ( amount, y ) => ( {
	type: 'statement',
	rank: 'normal',
	mainsnak: {
		snaktype: 'value',
		property: 'P3',
		datavalue: { type: 'quantity', value: { amount: `+${ amount }`, unit: '1' } }
	},
	qualifiers: { P9: [ year( y ) ] },
	references: [ { snaks: { P11: [ {
		snaktype: 'value',
		property: 'P11',
		datavalue: { type: 'string', value: 'https://example.org/census' }
	} ] } } ]
} );

/**
 * Calls the Action API as the signed-in viewer.
 *
 * @param {Object} page A Playwright page
 * @param {Object} form The parameters
 * @return {Promise<Object>} The response body
 */
async function api( page, form ) {
	const tokens = await page.request.get( '/w/api.php?action=query&meta=tokens&type=csrf&format=json&formatversion=2' );
	const r = await page.request.post( '/w/api.php', {
		form: { ...form, token: ( await tokens.json() ).query.tokens.csrftoken, format: 'json', formatversion: '2' },
		headers: { Origin: new URL( page.url() ).origin }
	} );
	return r.json();
}

test( 'a Table is edited as a grid: predicted rows, pasted rows, a reason', async ( { page } ) => {
	await page.goto( '/wiki/Special:UserLogin?returnto=Item:Q1' );
	await page.getByLabel( 'Username' ).fill( 'Alice' );
	await page.getByLabel( 'Password' ).fill( process.env.E2E_OWNER_PASSWORD );
	await page.getByRole( 'button', { name: 'Log in', exact: true } ).click();
	await expect( page ).toHaveURL( /\/wiki\/Item:Q1$/ );

	// A town with three censuses, each with its year and the same source.
	const made = await api( page, {
		action: 'wbeditentity',
		new: 'item',
		data: JSON.stringify( {
			labels: { en: { language: 'en', value: 'Gridtown' } },
			claims: [ population( 100, 2001 ), population( 120, 2011 ), population( 150, 2021 ) ]
		} )
	} );
	const id = made.entity.id;
	await page.goto( `/wiki/Item:${ id }` );
	const group = page.locator( '[data-region="statements/P3"]' );
	await expect( group ).toHaveAttribute( 'data-shape', 'table' );
	await expect( group ).toHaveAttribute( 'data-columns', 'P9' );

	await group.getByRole( 'button', { name: 'Edit the values of population' } ).click();
	const editor = page.locator( '.ts-group-editor' );
	const grid = editor.getByRole( 'table', { name: 'population' } );
	await expect( grid.getByRole( 'columnheader', { name: 'point in time' } ) ).toBeVisible();
	await expect( grid.getByRole( 'textbox', { name: 'point in time, population 3' } ) ).toHaveValue( '2021' );

	// Add value predicts the row: the column's cell carries over the row above, and the
	// source every other value cites comes with it.
	await editor.getByRole( 'button', { name: 'Add value' } ).click();
	await expect( grid.getByRole( 'textbox', { name: 'point in time, population 4' } ) ).toHaveValue( '2021' );
	await expect( editor.getByRole( 'checkbox', { name: 'Same source as the other values' } ) ).toBeChecked();
	await grid.getByRole( 'textbox', { name: 'population 4: Amount' } ).fill( '160' );
	await grid.getByRole( 'textbox', { name: 'point in time, population 4' } ).fill( '2022' );

	// Paste rows: what is wrong is said by row and column, and nothing is added.
	await editor.getByRole( 'button', { name: 'Paste rows' } ).click();
	const box = editor.getByRole( 'textbox', { name: /^Rows copied from a spreadsheet.*population, point in time$/ } );
	await box.fill( '170\t2023\nmany\t2024' );
	await editor.getByRole( 'button', { name: 'Add these rows' } ).click();
	await expect( editor.getByText( 'Row 2, column 1: enter a number, such as 42 or 3.14.' ) ).toBeVisible();
	await expect( grid.getByRole( 'textbox', { name: /: Amount$/ } ) ).toHaveCount( 4 );
	await box.fill( '170\t2023\n180\t2024' );
	await editor.getByRole( 'button', { name: 'Add these rows' } ).click();
	await expect( grid.getByRole( 'textbox', { name: 'point in time, population 6' } ) ).toHaveValue( '2024' );

	// A deprecated value is asked for its reason, under its row.
	await grid.getByRole( 'combobox', { name: 'Rank, population 1' } ).click();
	await page.getByRole( 'option', { name: 'Deprecated' } ).click();
	const reason = grid.getByRole( 'textbox', { name: 'Reason for deprecation, population 1' } );
	await expect( reason ).toBeVisible();
	await reason.fill( 'counted twice' );

	expect( violations( await new AxeBuilder( { page } ).include( '.ts-group-editor' ).analyze() ) ).toEqual( [] );

	await editor.getByRole( 'button', { name: 'Save' } ).click();
	await expect( editor ).toHaveCount( 0 );
	await expect( group ).toContainText( '180' );

	const saved = ( await ( await page.request.get(
		`/w/api.php?action=wbgetentities&ids=${ id }&props=claims&format=json&formatversion=2`
	) ).json() ).entities[ id ].claims.P3;
	expect( saved ).toHaveLength( 6 );
	const by = ( amount ) => saved.find( ( c ) => c.mainsnak.datavalue.value.amount === `+${ amount }` );
	expect( by( 100 ).rank ).toBe( 'deprecated' );
	expect( by( 100 ).qualifiers.P12[ 0 ].datavalue.value ).toBe( 'counted twice' );
	for ( const [ amount, y ] of [ [ 160, 2022 ], [ 170, 2023 ], [ 180, 2024 ] ] ) {
		expect( by( amount ).qualifiers.P9[ 0 ].datavalue.value.time ).toBe( `+${ y }-00-00T00:00:00Z` );
		expect( by( amount ).references[ 0 ].snaks.P11[ 0 ].datavalue.value ).toBe( 'https://example.org/census' );
	}

	// The reason is a reason, not a column, when the group is opened again.
	await page.reload();
	await group.getByRole( 'button', { name: 'Edit the values of population' } ).click();
	await expect( grid.getByRole( 'columnheader', { name: 'note' } ) ).toHaveCount( 0 );
	const mores = grid.getByRole( 'button', { name: /^More, population \d$/ } );
	await expect( mores ).toHaveCount( 6 );
	for ( const more of await mores.all() ) {
		await more.click();
	}
	await expect( grid.getByRole( 'textbox', { name: /^Reason for deprecation, population \d$/ } ) ).toHaveValue( 'counted twice' );
	await editor.getByRole( 'button', { name: 'Cancel' } ).click();
} );

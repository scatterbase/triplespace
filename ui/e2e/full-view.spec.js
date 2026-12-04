// "Open full view" (19 §4.3; ADR 0003 §3, A23): a group of more than 25 values shows its
// first ten, then the link to the page that holds every value of that one property, paged,
// sorted and filtered by a form that works by GET. The item is made here, with 30 values of
// a new string property.
import { test, expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';

// axe runs as a script; the pages themselves need none.
test.use( { javaScriptEnabled: true } );

/**
 * A write to the Action API as the signed-in viewer.
 *
 * @param {Object} page A Playwright page
 * @param {Object} params The parameters, without the token
 * @return {Promise<Object>} The response body
 */
async function write( page, params ) {
	const tokens = await page.request.get( '/w/api.php?action=query&meta=tokens&type=csrf&format=json&formatversion=2' );
	const token = ( await tokens.json() ).query.tokens.csrftoken;
	const r = await page.request.post( '/w/api.php', {
		form: { ...params, token, format: 'json', formatversion: '2' },
		headers: { Origin: new URL( page.url() ).origin }
	} );
	return r.json();
}

test( 'a large group opens its full view, which pages, sorts and filters', async ( { page } ) => {
	await page.goto( '/wiki/Special:UserLogin?returnto=Item:Q1' );
	await page.getByLabel( 'Username' ).fill( 'Alice' );
	await page.getByLabel( 'Password' ).fill( process.env.E2E_OWNER_PASSWORD );
	await page.getByRole( 'button', { name: 'Log in', exact: true } ).click();
	await page.waitForURL( '**/wiki/Item:Q1' );

	const property = ( await write( page, {
		action: 'wbeditentity',
		new: 'property',
		data: JSON.stringify( { labels: { en: { language: 'en', value: 'shelf mark' } }, datatype: 'string' } )
	} ) ).entity.id;
	const claims = Array.from( { length: 30 }, ( _, i ) => ( {
		type: 'statement',
		rank: 'normal',
		mainsnak: {
			snaktype: 'value',
			property,
			datavalue: { type: 'string', value: `shelf ${ String( i + 1 ).padStart( 2, '0' ) }` }
		}
	} ) );
	const item = ( await write( page, {
		action: 'wbeditentity',
		new: 'item',
		data: JSON.stringify( { labels: { en: { language: 'en', value: 'a long shelf' } }, claims } )
	} ) ).entity.id;

	await page.goto( `/wiki/Item:${ item }` );
	const group = page.locator( `[data-region="statements/${ property }"]` );
	await expect( group ).toContainText( 'Show 20 more values' );
	await group.getByRole( 'link', { name: 'Open full view' } ).click();
	expect( new URL( page.url() ).pathname + new URL( page.url() ).search ).toBe( `/wiki/Item:${ item }?property=${ property }` );

	const view = page.locator( '.ts-full-view' );
	await expect( view.getByRole( 'heading', { name: 'shelf mark: all values' } ) ).toBeVisible();
	await expect( view.getByRole( 'status' ) ).toHaveText( 'Values 1 to 30 of 30' );
	await expect( view.locator( 'tbody tr' ) ).toHaveCount( 30 );
	const violations = async () => ( await new AxeBuilder( { page } ).include( 'main' ).analyze() )
		.violations.map( ( v ) => `${ v.id }: ${ v.nodes.map( ( n ) => n.html ).join( ' | ' ) }` );
	expect( await violations() ).toEqual( [] );

	// Ten to a page, the largest first.
	await view.getByLabel( 'Values per page' ).fill( '10' );
	await view.locator( 'select[name="sort"]' ).selectOption( { label: 'Value' } );
	await view.locator( 'select[name="dir"]' ).selectOption( { label: 'Descending' } );
	await view.getByRole( 'button', { name: 'Show' } ).click();
	await expect( view.getByRole( 'status' ) ).toHaveText( 'Values 1 to 10 of 30' );
	await expect( view.locator( 'tbody tr' ) ).toHaveCount( 10 );
	await expect( view.locator( 'tbody tr' ).first() ).toContainText( 'shelf 30' );
	await view.getByRole( 'link', { name: 'Next 10' } ).click();
	await expect( view.getByRole( 'status' ) ).toHaveText( 'Values 11 to 20 of 30' );
	await expect( view.locator( 'tbody tr' ).first() ).toContainText( 'shelf 20' );
	await expect( view.getByRole( 'link', { name: 'Previous 10' } ) ).toBeVisible();
	expect( await violations() ).toEqual( [] );

	// The filter keeps what contains the text, and the form keeps the sort.
	await view.getByLabel( 'Contains' ).fill( 'SHELF 2' );
	await view.getByRole( 'button', { name: 'Show' } ).click();
	await expect( view.getByRole( 'status' ) ).toHaveText( 'Values 1 to 10 of 10' );
	await expect( view.locator( 'tbody tr' ).first() ).toContainText( 'shelf 29' );
	await expect( view.locator( 'select[name="sort"]' ) ).toHaveValue( 'value' );
	await view.getByLabel( 'Contains' ).fill( 'no such shelf' );
	await view.getByRole( 'button', { name: 'Show' } ).click();
	await expect( view.getByRole( 'status' ) ).toHaveText( 'No value matches.' );
	await expect( view.locator( 'table' ) ).toHaveCount( 0 );

	// And back to the group.
	await view.getByRole( 'link', { name: 'Back to all statements' } ).click();
	await page.waitForURL( `**/wiki/Item:${ item }#${ property }` );
} );

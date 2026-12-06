// Inverse statements (ADR 0116; chapter 04): with the `inverse-property` role bound, a
// statement whose property declares an inverse projects that inverse onto the item it
// names. Here *part of* declares *has part*: a page of a scrapbook says it is part of the
// scrapbook, and the scrapbook's page then shows the page among its parts, which nobody
// wrote there. The role is bound from the command line, as an operator binds it, and the
// worker run.sh starts carries the projection.
import { test, expect } from '@playwright/test';
import { execFileSync } from 'node:child_process';

/**
 * Posts a write to the Action API as the page's session.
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

test( 'a statement projects its inverse onto the item it names', async ( { page } ) => {
	await page.goto( '/wiki/Special:UserLogin?returnto=Project:Home' );
	await page.getByLabel( 'Username' ).fill( 'Alice' );
	await page.getByLabel( 'Password' ).fill( process.env.E2E_OWNER_PASSWORD );
	await page.getByRole( 'button', { name: 'Log in', exact: true } ).click();
	await page.waitForURL( '**/wiki/Project:Home' );

	const mint = async ( kind, label, datatype ) => {
		const data = { labels: { en: { language: 'en', value: label } } };
		if ( datatype ) {
			data.datatype = datatype;
		}
		const r = await write( page, { action: 'wbeditentity', new: kind, data: JSON.stringify( data ) } );
		expect( r.success, JSON.stringify( r ) ).toBe( 1 );
		return r.entity.id;
	};
	const claim = async ( entity, property, type, id ) => {
		const r = await write( page, {
			action: 'wbcreateclaim', entity, property, snaktype: 'value',
			value: JSON.stringify( { 'entity-type': type, id } )
		} );
		expect( r.success, JSON.stringify( r ) ).toBe( 1 );
	};
	const hasPart = await mint( 'property', 'has part', 'wikibase-item' );
	const partOf = await mint( 'property', 'part of', 'wikibase-item' );
	const inverse = await mint( 'property', 'inverse property', 'wikibase-property' );
	const whole = await mint( 'item', 'A scrapbook' );
	const part = await mint( 'item', 'A page of the scrapbook' );
	await claim( partOf, inverse, 'property', hasPart );
	await claim( part, partOf, 'item', whole );

	// With no role bound the statement projects nothing (0116 §1).
	await page.goto( `/wiki/Item:${ whole }` );
	await expect( page.locator( '#content' ) ).not.toContainText( 'has part' );

	// Binding the role reaches the statement already written (0116 §5 rule 3).
	execFileSync( `${ process.env.E2E_BIN }/triplespace`, [
		'role', 'set', '--tenant', 'librarybase', '--role', 'inverse-property',
		'--property', inverse, '--reason', 'e2e'
	] );
	await expect( async () => {
		await page.goto( `/wiki/Item:${ whole }` );
		await expect( page.locator( '#content' ) ).toContainText( 'has part', { timeout: 500 } );
	} ).toPass( { timeout: 20000 } );
	await expect( page.locator( '#content' ).getByRole( 'link', { name: 'A page of the scrapbook' } ) ).toBeVisible();
	// The projection is no edit of the scrapbook's: its history holds its creation alone.
	await page.goto( `/wiki/Item:${ whole }?action=history` );
	await expect( page.locator( '.ts-change' ) ).toHaveCount( 1 );
} );

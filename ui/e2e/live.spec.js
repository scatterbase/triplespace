// The Live updates switch of a feed page (chapter 16 §4.4; 19 §5.3; ADR 0020 A23).
// Without JavaScript the switch is not shown and the page reads as before. With it, the
// switch subscribes the page to its own stream, and an edit made elsewhere appears in the
// open page's list without a reload. Then axe.
import { test, expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';

/**
 * Logs Alice in through the site's own form.
 *
 * @param {Object} page A Playwright page
 * @param {string} returnto The title to come back to
 */
async function logIn( page, returnto ) {
	await page.goto( `/wiki/Special:UserLogin?returnto=${ encodeURIComponent( returnto ) }` );
	await page.getByLabel( 'Username' ).fill( 'Alice' );
	await page.getByLabel( 'Password' ).fill( process.env.E2E_OWNER_PASSWORD );
	await page.getByRole( 'button', { name: 'Log in', exact: true } ).click();
}

/**
 * Makes an Action API write as the page's session.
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

/**
 * axe's violations within a part of the page, as text.
 *
 * @param {Object} page A Playwright page
 * @param {string} selector The part
 * @return {Promise<string[]>}
 */
async function axe( page, selector ) {
	const results = await new AxeBuilder( { page } ).include( selector ).analyze();
	return results.violations.map( ( v ) => `${ v.id }: ${ v.nodes.map( ( n ) => n.html ).join( ' | ' ) }` );
}

test( 'without JavaScript the switch is not shown', async ( { page } ) => {
	await page.goto( '/wiki/Special:RecentChanges' );
	await expect( page.locator( '.ts-changes__table' ) ).toBeVisible();
	await expect( page.locator( '.ts-live' ) ).toBeHidden();
} );

test.describe( 'with JavaScript', () => {
	test.use( { javaScriptEnabled: true } );

	test( 'an edit made elsewhere appears in the open list without a reload', async ( { page } ) => {
		await logIn( page, 'Special:RecentChanges' );
		await expect( page ).toHaveURL( /Special:RecentChanges$/ );
		const live = page.locator( '.ts-live' );
		const toggle = page.getByRole( 'switch', { name: 'Live updates' } );
		await expect( toggle ).toBeVisible();
		await expect( toggle ).not.toBeChecked();
		expect( await axe( page, '.ts-live' ) ).toEqual( [] );

		// A mark on the document that a reload would lose.
		await page.evaluate( () => {
			document.documentElement.dataset.sameDocument = 'yes';
		} );
		const label = `Live update ${ Date.now() }`;
		await expect( page.locator( '.ts-changes__table' ) ).not.toContainText( label );

		await toggle.check();
		await expect( live ).toHaveClass( /ts-live--connected/ );
		const made = await write( page, {
			action: 'wbeditentity',
			new: 'item',
			data: JSON.stringify( { labels: { en: { language: 'en', value: label } } } )
		} );
		expect( made.success ).toBe( 1 );

		const row = page.locator( '.ts-change' ).filter( { hasText: label } );
		await expect( row ).toBeVisible();
		await expect( row ).toContainText( made.entity.id );
		await expect( page.locator( '.ts-live__status' ) ).toHaveText( /^List updated at \d\d:\d\d$/ );
		await expect( page.locator( 'html' ) ).toHaveAttribute( 'data-same-document', 'yes' );
		await expect( toggle ).toBeChecked();
		expect( await axe( page, '.ts-live' ) ).toEqual( [] );
		expect( await axe( page, '[data-ts-live-region]' ) ).toEqual( [] );

		// Switched off, the page stays as it is: a later edit does not reach it.
		await toggle.uncheck();
		await expect( live ).not.toHaveClass( /ts-live--on/ );
		const later = `${ label } again`;
		const second = await write( page, {
			action: 'wbeditentity',
			new: 'item',
			data: JSON.stringify( { labels: { en: { language: 'en', value: later } } } )
		} );
		expect( second.success ).toBe( 1 );
		await page.waitForTimeout( 2500 );
		await expect( page.locator( '.ts-changes__table' ) ).not.toContainText( later );
		await page.reload();
		await expect( page.locator( '.ts-changes__table' ) ).toContainText( later );
	} );

	test( 'the watchlist has the switch, and an older page of a feed has none', async ( { page } ) => {
		await logIn( page, 'Special:Watchlist' );
		await expect( page.getByRole( 'switch', { name: 'Live updates' } ) ).toBeVisible();
		await page.goto( '/wiki/Special:RecentChanges?limit=50' );
		await expect( page.getByRole( 'switch', { name: 'Live updates' } ) ).toBeVisible();
		const older = page.locator( '.ts-changes a[rel="next"]' );
		if ( await older.count() ) {
			await older.first().click();
			await expect( page.locator( '.ts-changes__table' ) ).toBeVisible();
			await expect( page.locator( '.ts-live' ) ).toHaveCount( 0 );
		}
	} );
} );

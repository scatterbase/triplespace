// Special:MergeItems and Special:RedirectEntity without JavaScript (ADR 0047 §5; architecture
// 21 §3.1), through the real API, on items made here so no other spec's entities change.
import { test, expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';

/**
 * Logs Alice in through the site's own form, returning to `title`.
 *
 * @param {Object} page A Playwright page
 * @param {string} title The page to return to
 */
async function logIn( page, title ) {
	await page.goto( `/wiki/Special:UserLogin?returnto=${ title }` );
	await page.getByLabel( 'Username' ).fill( 'Alice' );
	await page.getByLabel( 'Password' ).fill( process.env.E2E_OWNER_PASSWORD );
	await page.getByRole( 'button', { name: 'Log in', exact: true } ).click();
	await page.waitForURL( `**/wiki/${ title }` );
}

/**
 * Makes an item through the site's form.
 *
 * @param {Object} page A Playwright page, logged in
 * @param {string} label Its label
 * @param {string} description Its description
 * @return {Promise<string>} Its ID
 */
async function newItem( page, label, description ) {
	await page.goto( '/wiki/Special:NewItem' );
	await page.getByLabel( 'Label', { exact: true } ).fill( label );
	await page.getByLabel( 'Description', { exact: true } ).fill( description );
	await page.getByRole( 'button', { name: 'Create item' } ).click();
	await expect( page ).toHaveURL( /\/wiki\/Item:Q\d+$/ );
	return page.url().match( /Item:(Q\d+)$/ )[ 1 ];
}

/**
 * axe's violations in the page as it stands, as text. The page is the answer to a posted
 * form, so its markup is read into a page that runs scripts.
 *
 * @param {Object} browser A Playwright browser
 * @param {Object} page The page to check
 * @return {Promise<string[]>}
 */
async function axe( browser, page ) {
	const context = await browser.newContext( { javaScriptEnabled: true } );
	const p = await context.newPage();
	await p.route( page.url(), async ( route ) => route.fulfill( { contentType: 'text/html', body: await page.content() } ) );
	await p.goto( page.url() );
	const results = await new AxeBuilder( { page: p } )
		.withTags( [ 'wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa' ] )
		.analyze();
	await context.close();
	return results.violations.map( ( v ) => `${ v.id }: ${ v.nodes.map( ( n ) => n.target ).join( ', ' ) }` );
}

test( 'a reader is asked to log in, and comes back to the form', async ( { page } ) => {
	await page.goto( '/wiki/Special:MergeItems?fromid=Q6&toid=Q7' );
	await expect( page.getByText( 'Log in to do this.' ) ).toBeVisible();
	await page.locator( '#content' ).getByRole( 'link', { name: 'Log in' } ).click();
	await page.getByLabel( 'Username' ).fill( 'Alice' );
	await page.getByLabel( 'Password' ).fill( process.env.E2E_OWNER_PASSWORD );
	await page.getByRole( 'button', { name: 'Log in', exact: true } ).click();
	await expect( page.getByLabel( 'The ID to merge from' ) ).toBeVisible();

	// An address fills the form and merges nothing.
	await page.goto( '/wiki/Special:MergeItems?fromid=Q6&toid=Q7' );
	await expect( page.getByLabel( 'The ID to merge from' ) ).toHaveValue( 'Q6' );
	await expect( page.getByLabel( 'The ID to merge to' ) ).toHaveValue( 'Q7' );
	await expect( page.locator( '.cdx-message' ) ).toHaveCount( 0 );
} );

test( 'two items are merged past a conflict, then whole', async ( { page, browser } ) => {
	await logIn( page, 'Special:NewItem' );
	const one = await newItem( page, 'Merged in e2e', 'one of the two' );
	const two = await newItem( page, 'Merges in e2e', 'the other' );
	const three = await newItem( page, 'Third in e2e', '' );

	await page.goto( '/wiki/Special:MergeItems' );
	await expect( page.getByRole( 'heading', { level: 1 } ) ).toHaveText( 'Merge two items' );
	await expect( page.getByRole( 'checkbox' ) ).toHaveCount( 0 );
	await page.getByLabel( 'The ID to merge from' ).fill( one );
	await page.getByLabel( 'The ID to merge to' ).fill( two );
	await page.getByRole( 'button', { name: 'Merge items' } ).click();
	await expect( page.locator( '.cdx-message--error' ) ).toContainText( 'Conflicting descriptions for language en.' );
	expect( await axe( browser, page ) ).toEqual( [] );
	await page.getByLabel( 'Merge, and leave conflicting descriptions on the first item' ).check();
	await page.getByRole( 'button', { name: 'Merge items' } ).click();
	await expect( page.locator( '.cdx-message--warning' ) ).toContainText( 'It is not a redirect.' );

	await page.getByLabel( 'The ID to merge from' ).fill( three );
	await page.getByLabel( 'The ID to merge to' ).fill( two );
	await page.getByRole( 'button', { name: 'Merge items' } ).click();
	await expect( page.locator( '.cdx-message--success' ) ).toContainText( `${ three } was merged into ${ two } and redirected.` );
	expect( await axe( browser, page ) ).toEqual( [] );

	// The merged item's address shows the other, which has its label as an alias.
	await page.locator( '.ts-merge__entities' ).getByRole( 'link', { name: three, exact: true } ).click();
	await expect( page.getByRole( 'heading', { level: 1 } ) ).toHaveText( 'Merges in e2e' );
	await expect( page.locator( '[data-region="terms"]' ) ).toContainText( 'Third in e2e' );
} );

test( 'a redirect of an item that says something is refused, with what to do instead', async ( { page, browser } ) => {
	await logIn( page, 'Special:NewItem' );
	const one = await newItem( page, 'Redirected in e2e', '' );
	await page.goto( `/wiki/Special:RedirectEntity?fromid=${ one }&toid=Q6` );
	await expect( page.getByRole( 'heading', { level: 1 } ) ).toHaveText( 'Redirect an entity' );
	await page.getByRole( 'button', { name: 'Redirect', exact: true } ).click();
	await expect( page.locator( '.cdx-message--error' ) ).toContainText( 'No redirect was made: ' );
	await expect( page.locator( '#content' ) ).toContainText( 'merge the two items instead' );
	expect( await axe( browser, page ) ).toEqual( [] );
} );

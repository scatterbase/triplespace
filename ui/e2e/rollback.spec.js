// Rollback from the site, submitted (ADR 0117; chapter 09 §6): the diff of a page's latest
// revision offers it, the form says what it will undo, and one submission undoes the latest
// author's whole run of edits. The other author registers in a second browser, where
// scripts run, since registration asks the browser to solve a challenge (ADR 0087 §5). The
// rest is with JavaScript off, and the form passes axe.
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
 * axe's WCAG 2.1 AA violations on a page, opened where scripts may run.
 *
 * @param {Object} browser A Playwright browser
 * @param {string} path
 * @param {boolean} [asOwner] Whether to log Alice in first
 * @return {Promise<string[]>}
 */
async function violations( browser, path, asOwner ) {
	const context = await browser.newContext( { javaScriptEnabled: true } );
	const page = await context.newPage();
	if ( asOwner ) {
		await logIn( page, 'Project:Home' );
	}
	await page.goto( path );
	const results = await new AxeBuilder( { page } )
		.withTags( [ 'wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa' ] )
		.analyze();
	await context.close();
	return results.violations.map(
		( v ) => `${ v.id }: ${ v.nodes.map( ( n ) => n.target ).join( ', ' ) }`
	);
}

/**
 * Saves a page through the edit form.
 *
 * @param {Object} page A Playwright page
 * @param {string} title
 * @param {string} text
 */
async function save( page, title, text ) {
	await page.goto( `/w/index.php?title=${ title }&action=edit` );
	await page.locator( '#wpTextbox1' ).fill( text );
	await page.locator( 'button[name="wpSave"]' ).click();
	await page.waitForURL( ( url ) => !url.searchParams.has( 'action' ) );
}

const TITLE = 'Project:Rolled_back';
const OTHER = 'Hasty Editor';

test.describe.configure( { mode: 'serial' } );

test( 'a page is written by the owner, then twice by someone else', async ( { browser, page } ) => {
	await logIn( page, 'Project:Home' );
	await save( page, TITLE, 'As it should be.' );
	const context = await browser.newContext( { javaScriptEnabled: true } );
	const other = await context.newPage();
	await other.goto( '/wiki/Special:CreateAccount?returnto=Special:SpecialPages' );
	await other.getByLabel( 'Username' ).fill( OTHER );
	await other.getByLabel( 'Password', { exact: true } ).fill( 'rollback-password-1' );
	await other.getByLabel( 'Confirm password' ).fill( 'rollback-password-1' );
	await other.getByRole( 'button', { name: 'Create your account' } ).click();
	await other.waitForURL( '**/wiki/Special:SpecialPages', { timeout: 60000 } );
	await save( other, TITLE, 'As it should be.\n\nUnwanted, once.' );
	await save( other, TITLE, 'As it should be.\n\nUnwanted, twice.' );
	await context.close();
	await page.goto( `/wiki/${ TITLE }` );
	await expect( page.getByText( 'Unwanted, twice.' ) ).toBeVisible();
} );

test( 'the owner rolls both edits back in one step', async ( { browser, page } ) => {
	await logIn( page, 'Project:Home' );
	await page.goto( `/wiki/${ TITLE }?action=history` );
	const [ latest, before ] = await page.locator( 'input[name="diff"]' ).evaluateAll( ( els ) => els.map( ( e ) => e.value ) );
	await page.goto( `/wiki/${ TITLE }?diff=${ latest }&oldid=${ before }` );
	await page.locator( '.ts-diff__actions' ).getByRole( 'link', { name: `Roll back ${ OTHER }'s edits` } ).click();
	await expect( page.getByRole( 'heading', { level: 1 } ) ).toContainText( 'Roll back' );
	await expect( page.getByText( 'Rolling back undoes every edit' ) ).toBeVisible();
	const form = new URL( page.url() );
	expect( await violations( browser, form.pathname + form.search, true ) ).toEqual( [] );

	await page.getByLabel( 'Summary (optional)' ).fill( 'e2e: unwanted' );
	await page.getByRole( 'button', { name: 'Roll back' } ).click();
	// Back on the page, as it was before the other author's first edit.
	await page.goto( `/wiki/${ TITLE }` );
	await expect( page.getByText( 'As it should be.' ) ).toBeVisible();
	await expect( page.getByText( 'Unwanted' ) ).toHaveCount( 0 );
	// One new revision, the owner's, with the summary.
	await page.goto( `/wiki/${ TITLE }?action=history` );
	const rows = page.locator( '.ts-change' );
	await expect( rows ).toHaveCount( 4 );
	await expect( rows.first() ).toContainText( 'Alice' );
	await expect( rows.first() ).toContainText( 'e2e: unwanted' );

	// The same form again has nothing of theirs left to undo, and says who edited last.
	await page.goto( form.pathname + form.search );
	await expect( page.locator( '.cdx-message--warning' ) ).toContainText( `The latest edit is by Alice, not ${ OTHER }` );
	await expect( page.getByRole( 'button', { name: 'Roll back' } ) ).toHaveCount( 0 );
} );

test( 'a page with one author has nothing to roll back to', async ( { page } ) => {
	await logIn( page, 'Project:Home' );
	await save( page, 'Project:Only_mine', 'Mine.' );
	await page.goto( '/w/index.php?title=Project:Only_mine&action=rollback&from=Alice' );
	await page.getByRole( 'button', { name: 'Roll back' } ).click();
	await expect( page.locator( '.cdx-message--error' ) ).toContainText( 'Every revision is by the same person' );
} );

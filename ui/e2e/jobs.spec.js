// A job's revert from its page (ADR 0104 §3, §6; chapter 21): Special:Jobs lists the jobs,
// a job's page offers the revert to who may run it, the worker carries it, and the posts
// the job wrote are hidden with it. run.sh imports revert-export.xml as a job of its own
// for this. The thread the job began comes back through Special:Undelete, and a post is
// shown again through Special:RevisionDelete. With JavaScript off, and axe.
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

test.describe.configure( { mode: 'serial' } );

test( 'the jobs are listed, and a reader is offered no revert', async ( { page } ) => {
	await page.goto( '/wiki/Special:Jobs' );
	const row = page.getByRole( 'row' ).filter( { hasText: 'quaywiki' } );
	await expect( row ).toContainText( 'Finished' );
	await expect( row ).toContainText( 'import' );
	await row.getByRole( 'link', { name: /^Job \d+$/ } ).click();
	await expect( page.getByRole( 'heading', { level: 1 } ) ).toHaveText( /^Job \d+$/ );
	await expect( page.locator( '.ts-job__counts' ) ).toContainText( 'Created' );
	await expect( page.getByRole( 'button', { name: 'Revert' } ) ).toHaveCount( 0 );
	// What the job wrote is there to read.
	await page.goto( '/wiki/Talk:Quay' );
	await expect( page.locator( '.ts-thread' ).filter( { hasText: 'Merge proposal' } ) ).toHaveCount( 1 );
} );

test( 'the owner reverts the job from its page, and its posts are hidden', async ( { browser, page } ) => {
	await logIn( page, 'Special:Jobs' );
	await page.getByRole( 'row' ).filter( { hasText: 'quaywiki' } ).getByRole( 'link', { name: /^Job \d+$/ } ).click();
	const job = page.url();
	expect( await violations( browser, new URL( job ).pathname, true ) ).toEqual( [] );
	await expect( page.getByText( 'A new job appends the inverse of each record this job wrote' ) ).toBeVisible();
	await page.getByLabel( 'Reason' ).fill( 'e2e: imported by mistake' );
	await page.getByRole( 'button', { name: 'Revert' } ).click();
	await expect( page.getByText( 'The revert is queued' ) ).toBeVisible();

	// The worker carries the revert; the job's page says so once it has.
	await expect( async () => {
		await page.goto( job );
		await expect( page.locator( '.ts-job__identity .ts-job-status' ) ).toHaveText( 'Reverted' );
	} ).toPass( { timeout: 30000 } );
	await expect( page.locator( '.ts-job' ) ).toContainText( 'Reverted by' );
	// The revert is a job of its own, in the list.
	await page.goto( '/wiki/Special:Jobs' );
	await expect( page.getByRole( 'row' ).filter( { has: page.locator( 'code', { hasText: /^revert$/ } ) } ) ).toHaveCount( 1 );
} );

test( 'a reader no longer finds what the reverted job wrote', async ( { page } ) => {
	// The imported page is deleted, and the thread's posts say only that they were removed.
	const article = await page.goto( '/wiki/Quay' );
	expect( article.status() ).toBe( 404 );
	await page.goto( '/wiki/Talk:Quay' );
	await expect( page.getByText( 'Merge this with Port?' ) ).toHaveCount( 0 );
	await expect( page.getByText( 'No, they differ.' ) ).toHaveCount( 0 );
	// The other import is untouched.
	await page.goto( '/wiki/Talk:Harbour' );
	await page.locator( '.ts-thread summary' ).first().click();
	await expect( page.getByText( 'No, they differ.' ) ).toBeVisible();
} );

test( 'the owner undeletes the thread and shows one of its posts again', async ( { browser, page } ) => {
	// The thread the job began was deleted with it and comes back through Special:Undelete;
	// its posts were hidden one by one, and each is shown again from the thread's own page,
	// through Special:RevisionDelete (ADR 0023 A20).
	await logIn( page, 'Special:Undelete' );
	await page.locator( 'main' ).getByRole( 'link', { name: /^Thread:/ } ).first().click();
	await page.getByRole( 'button', { name: 'Undelete' } ).click();
	const thread = new URL( page.url() ).pathname;
	// The owner reads the hidden posts, each marked as hidden from readers.
	const posts = page.locator( '.ts-post' ).filter( { hasText: 'This comment is hidden from readers.' } );
	await expect( posts ).not.toHaveCount( 0 );
	const post = posts.filter( { hasText: 'No, they differ.' } );
	await post.getByRole( 'link', { name: 'Change visibility' } ).click();
	await expect( page.getByRole( 'heading', { level: 1 } ) ).toHaveText( 'Change visibility' );
	// The form says what is hidden of the post now.
	await expect( page.locator( '.ts-revdel__state' ) ).toContainText( 'hidden now: Text' );
	const form = new URL( page.url() );
	expect( await violations( browser, form.pathname + form.search, true ) ).toEqual( [] );

	// Nothing chosen is refused; Show for the text lifts the hiding.
	await page.getByRole( 'button', { name: 'Change visibility' } ).click();
	await expect( page.locator( '.cdx-message--error' ) ).toContainText( 'Choose Hide or Show' );
	await page.getByLabel( 'Text' ).selectOption( 'show' );
	await page.getByLabel( 'Reason' ).fill( 'e2e: this one stays' );
	await page.getByRole( 'button', { name: 'Change visibility' } ).click();
	await expect( page.locator( '.cdx-message--success' ) ).toContainText( 'The visibility was changed.' );
	await expect( page.locator( '.ts-revdel__state' ) ).toContainText( 'nothing is hidden' );
	await page.getByRole( 'link', { name: /^Back to Thread:/ } ).click();
	expect( new URL( page.url() ).pathname ).toBe( thread );

	// A reader sees that post, and of the others only that they were removed; a reader is
	// offered no way to the form, and the form itself asks them to log in.
	const context = await browser.newContext();
	const reader = await context.newPage();
	await reader.goto( thread );
	await expect( reader.getByText( 'No, they differ.' ) ).toBeVisible();
	await expect( reader.getByText( '(comment removed)' ).first() ).toBeVisible();
	await expect( reader.getByRole( 'link', { name: 'Change visibility' } ) ).toHaveCount( 0 );
	await reader.goto( form.pathname + form.search );
	await expect( reader.getByLabel( 'Text' ) ).toHaveCount( 0 );
	await context.close();
} );

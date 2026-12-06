// What the web tier adds around a page (ADR 0057; chapter 20): a request ID on every
// response (§11), the notice a redirect leaves for the page it leads to, shown once (§5),
// the purge form on a page's own URL (§14; chapter 11 §4.6), and health, readiness and
// metrics on a listener apart from the public one (§11). With JavaScript off, and axe.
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
 * axe's WCAG 2.1 AA violations on the page as it stands.
 *
 * @param {Object} page A Playwright page
 * @return {Promise<string[]>}
 */
async function violations( page ) {
	const results = await new AxeBuilder( { page } )
		.withTags( [ 'wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa' ] )
		.analyze();
	return results.violations.map(
		( v ) => `${ v.id }: ${ v.nodes.map( ( n ) => n.target ).join( ', ' ) }`
	);
}

test( 'every page carries a request ID, its own or the one the request brought', async ( { request } ) => {
	const first = await request.get( '/wiki/Item:Q6' );
	const second = await request.get( '/wiki/Item:Q6' );
	const ids = [ first, second ].map( ( r ) => r.headers()[ 'x-request-id' ] );
	for ( const id of ids ) {
		expect( id ).toMatch( /^[\w.-]{8,}$/ );
	}
	expect( ids[ 0 ] ).not.toBe( ids[ 1 ] );
	// Pages that are not found, and redirects, carry one too.
	const missing = await request.get( '/wiki/Project:No_such_page_at_all' );
	expect( missing.status() ).toBe( 404 );
	expect( missing.headers()[ 'x-request-id' ] ).toBeTruthy();
	// An ID the edge set is kept, so one request reads the same in every log.
	const given = await request.get( '/wiki/Item:Q6', { headers: { 'X-Request-Id': 'e2e-abc.1' } } );
	expect( given.headers()[ 'x-request-id' ] ).toBe( 'e2e-abc.1' );
} );

test( 'a saved edit says so once, on the page the save leads to', async ( { page } ) => {
	await logIn( page, 'Project:Noticed' );
	await page.goto( '/w/index.php?title=Project:Noticed&action=edit' );
	await page.locator( '#wpTextbox1' ).fill( 'Noticed.' );
	const saved = page.waitForResponse( ( r ) => r.request().method() === 'POST' );
	await page.locator( 'button[name="wpSave"]' ).click();
	// The redirect leaves the notice in a cookie the page then spends.
	const redirect = await saved;
	expect( redirect.status() ).toBe( 303 );
	expect( await redirect.headerValue( 'set-cookie' ) ).toMatch( /^tsnotice=saved; .*HttpOnly/ );
	await expect( page.getByRole( 'heading', { level: 1 } ) ).toHaveText( 'librarybase:Noticed' );
	await expect( page.getByText( 'Your edit was saved.' ) ).toBeVisible();
	const cookies = await page.context().cookies();
	expect( cookies.find( ( c ) => c.name === 'tsnotice' ) ).toBeUndefined();
	// Shown once: the next read of the page, from either replica, does not repeat it.
	for ( let i = 0; i < 2; i++ ) {
		await page.reload();
		await expect( page.getByText( 'Noticed.', { exact: true } ) ).toBeVisible();
		await expect( page.getByText( 'Your edit was saved.' ) ).toHaveCount( 0 );
	}
} );

test( 'a page that shows a notice is nobody\'s to keep', async ( { page } ) => {
	// The cookie alone asks for the notice, so the page that carries it must not be cached.
	await page.context().addCookies( [ { name: 'tsnotice', value: 'saved', url: process.env.E2E_BASE } ] );
	const response = await page.goto( '/wiki/Item:Q6' );
	await expect( page.getByText( 'Your edit was saved.' ) ).toBeVisible();
	expect( response.headers().etag ).toBeUndefined();
	expect( response.headers()[ 'cache-control' ] || '' ).not.toContain( 's-maxage' );
	// A value outside the set shows nothing.
	await page.context().addCookies( [ { name: 'tsnotice', value: 'pwned', url: process.env.E2E_BASE } ] );
	await page.goto( '/wiki/Item:Q6' );
	await expect( page.locator( '.cdx-message--success' ) ).toHaveCount( 0 );
} );

test( 'action=purge asks first, of any reader, and comes back to the page', async ( { browser, page } ) => {
	await page.goto( '/w/index.php?title=Item:Q6&action=purge' );
	await expect( page.getByRole( 'heading', { level: 1 } ) ).toHaveText( 'Purge Item:Q6' );
	await expect( page.getByText( 'Clear the cached copies of this page' ) ).toBeVisible();
	await page.getByRole( 'button', { name: 'Purge' } ).click();
	await expect( page ).toHaveURL( /\/wiki\/Item:Q6$/ );
	// A title that names nothing comes back to the form, saying so.
	await page.goto( '/w/index.php?title=Project:No_such_page_at_all&action=purge' );
	await page.getByRole( 'button', { name: 'Purge' } ).click();
	await expect( page.locator( '.cdx-message--error' ) ).toBeVisible();

	const context = await browser.newContext( { javaScriptEnabled: true } );
	const p = await context.newPage();
	await p.goto( '/w/index.php?title=Item:Q6&action=purge' );
	expect( await violations( p ) ).toEqual( [] );
	await context.close();
} );

test( 'health, readiness and metrics are served apart from the site', async ( { request } ) => {
	const admin = process.env.E2E_ADMIN;
	for ( const path of [ '/healthz', '/readyz' ] ) {
		const r = await request.get( admin + path );
		expect( r.status(), path ).toBe( 200 );
		expect( ( await r.text() ).trim() ).toBe( 'ok' );
	}
	const metrics = await request.get( `${ admin }/metrics` );
	expect( metrics.status() ).toBe( 200 );
	expect( metrics.headers()[ 'content-type' ] ).toContain( 'text/plain' );
	expect( await metrics.text() ).toMatch( /^# TYPE \w+ (counter|histogram|gauge)$/m );
	// The public listener serves none of them.
	for ( const path of [ '/healthz', '/readyz', '/metrics' ] ) {
		const r = await request.get( path );
		expect( r.status(), path ).toBe( 404 );
	}
} );

test( 'a page asked for again is answered from the response cache', async ( { request } ) => {
	// Each replica keeps what it read for a public page (ADR 0057 §6), and counts what the
	// cache did with each request. After one request to each replica, more requests for
	// the same page are hits, or revalidations, on both.
	const kept = async () => {
		let n = 0;
		for ( const admin of [ process.env.E2E_ADMIN, process.env.E2E_ADMIN_2 ] ) {
			const text = await ( await request.get( `${ admin }/metrics` ) ).text();
			for ( const result of [ 'hit', 'revalidated' ] ) {
				const start = `web_response_cache_requests_total{result="${ result }"} `;
				const line = text.split( '\n' ).find( ( l ) => l.startsWith( start ) );
				expect( line, `${ admin }: ${ result }` ).toBeDefined();
				n += Number( line.slice( start.length ) );
			}
		}
		return n;
	};
	const replicas = new Set();
	for ( let i = 0; i < 2; i++ ) {
		replicas.add( ( await request.get( '/wiki/Item:Q6' ) ).headers()[ 'x-replica' ] );
	}
	expect( replicas.size ).toBe( 2 );
	const before = await kept();
	for ( let i = 0; i < 4; i++ ) {
		const r = await request.get( '/wiki/Item:Q6' );
		expect( r.status() ).toBe( 200 );
		expect( r.headers()[ 'cache-control' ] ).toContain( 'public' );
	}
	expect( await kept() - before ).toBeGreaterThanOrEqual( 4 );
} );

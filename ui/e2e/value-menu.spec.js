// A value's menu sets its rank (ADR 0003 §4; docs/architecture/19 §4.4, §4.7): "Make this
// the best value", which reads "Also a best value" once the group has one, and "Mark as
// deprecated…", which asks for a reason and writes it with the property the role map
// binds to `deprecation-reason` (here P12, "note").
import { test, expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';

test.use( { javaScriptEnabled: true } );

const violations = ( axe ) => axe.violations
	.map( ( v ) => `${ v.id }: ${ v.nodes.map( ( n ) => n.html ).join( ' | ' ) }` );

const population = ( amount ) => ( {
	type: 'statement',
	rank: 'normal',
	mainsnak: {
		snaktype: 'value',
		property: 'P3',
		datavalue: { type: 'quantity', value: { amount: `+${ amount }`, unit: '1' } }
	}
} );

async function api( page, form ) {
	const tokens = await page.request.get( '/w/api.php?action=query&meta=tokens&type=csrf&format=json&formatversion=2' );
	const r = await page.request.post( '/w/api.php', {
		form: { ...form, token: ( await tokens.json() ).query.tokens.csrftoken, format: 'json', formatversion: '2' },
		headers: { Origin: new URL( page.url() ).origin }
	} );
	return r.json();
}

test( 'a value is made the best value, and another marked as deprecated with a reason', async ( { page } ) => {
	await page.goto( '/wiki/Special:UserLogin?returnto=Item:Q1' );
	await page.getByLabel( 'Username' ).fill( 'Alice' );
	await page.getByLabel( 'Password' ).fill( process.env.E2E_OWNER_PASSWORD );
	await page.getByRole( 'button', { name: 'Log in', exact: true } ).click();
	await expect( page ).toHaveURL( /\/wiki\/Item:Q1$/ );

	const made = await api( page, {
		action: 'wbeditentity',
		new: 'item',
		data: JSON.stringify( {
			labels: { en: { language: 'en', value: 'Ranktown' } },
			claims: [ population( 100 ), population( 120 ), population( 150 ) ]
		} )
	} );
	const id = made.entity.id;
	const ranks = async () => {
		const r = await page.request.get(
			`/w/api.php?action=wbgetentities&ids=${ id }&props=claims&format=json&formatversion=2`
		);
		const claims = ( await r.json() ).entities[ id ].claims.P3;
		const amount = ( c ) => c.mainsnak.datavalue.value.amount;
		return Object.fromEntries( claims.map( ( c ) => [ amount( c ), c ] ) );
	};
	await page.goto( `/wiki/Item:${ id }` );
	const group = page.locator( '[data-region="statements/P3"]' );
	const menu = ( amount ) => group.getByRole( 'button', { name: `Actions for population: ${ amount }` } );
	await expect( menu( 100 ) ).toBeVisible();
	expect( violations( await new AxeBuilder( { page } ).include( '[data-region="statements/P3"]' ).analyze() ) ).toEqual( [] );

	// Make this the best value: saved at once, and the page says so.
	await menu( 120 ).click();
	await expect( page.getByRole( 'menuitem', { name: 'Mark as deprecated…' } ) ).toBeVisible();
	expect( violations( await new AxeBuilder( { page } ).include( '[data-region="statements/P3"]' ).analyze() ) ).toEqual( [] );
	await page.getByRole( 'menuitem', { name: 'Make this the best value' } ).click();
	await expect( group.getByText( 'Best value' ) ).toBeVisible();
	expect( ( await ranks() )[ '+120' ].rank ).toBe( 'preferred' );

	// With a best value in the group, another would be one more; the best value itself
	// is not offered what it already is.
	await menu( 120 ).click();
	await expect( page.getByRole( 'menuitem', { name: 'Mark as deprecated…' } ) ).toBeVisible();
	await expect( page.getByRole( 'menuitem', { name: /best value/ } ) ).toHaveCount( 0 );
	await page.keyboard.press( 'Escape' );
	await group.getByText( /other values/ ).click();
	await menu( 100 ).click();
	await expect( page.getByRole( 'menuitem', { name: 'Also a best value' } ) ).toBeVisible();

	// Mark as deprecated… asks for a reason first.
	await page.getByRole( 'menuitem', { name: 'Mark as deprecated…' } ).click();
	const dialog = page.getByRole( 'dialog', { name: 'Mark as deprecated' } );
	await expect( dialog ).toContainText( '“100” will stay on the page' );
	await dialog.getByRole( 'textbox', { name: /Reason for deprecation/ } ).fill( 'counted twice' );
	// The dialog fades in, and a colour read mid-fade is not the dialog's.
	await page.evaluate( () => Promise.all( document.getAnimations().map( ( a ) => a.finished ) ) );
	expect( violations( await new AxeBuilder( { page } ).include( '.ts-value-menu__dialog' ).analyze() ) ).toEqual( [] );
	await dialog.getByRole( 'button', { name: 'Save' } ).click();
	await expect( dialog ).toHaveCount( 0 );
	await expect( group.getByText( '1 deprecated' ) ).toBeVisible();
	const now = await ranks();
	expect( now[ '+100' ].rank ).toBe( 'deprecated' );
	expect( now[ '+100' ].qualifiers.P12[ 0 ].datavalue.value ).toBe( 'counted twice' );
	expect( now[ '+150' ].rank ).toBe( 'normal' );
} );

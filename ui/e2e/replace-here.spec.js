// Editing a mirrored entity (docs/architecture/19 §4.7; 18 §2.5; ADR 0084 §2, §3): a value
// a mirror owns says where it comes from; changing its rank corrects it here under its own
// ID, and changing anything else is Replace here, which hides it on this wiki and adds a
// statement of the wiki's own. The mirror's record is not touched.
//
// This file edits `Domain:wikipedia.org`, which `pages.spec.js` reads as a domain that
// only its mirror contributes to: it has to run after that file, as its name makes it.
import { test, expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';

test.use( { javaScriptEnabled: true } );

const ID = 'domain:wikipedia.org';
const THEIRS = `${ ID }$00000000-0000-0000-0000-0000000000B2`;

const violations = ( axe ) => axe.violations
	.map( ( v ) => `${ v.id }: ${ v.nodes.map( ( n ) => n.html ).join( ' | ' ) }` );

async function related( page ) {
	const r = await page.request.get(
		`/w/api.php?action=wbgetentities&ids=${ ID }&props=claims&format=json&formatversion=2`
	);
	return ( await r.json() ).entities[ ID ].claims.XDP8;
}

async function pick( page, box, text, option ) {
	await box.fill( text );
	await page.getByRole( 'option', { name: option } ).first().click();
}

test( 'a mirrored value is corrected or replaced here, never rewritten', async ( { page } ) => {
	await page.goto( '/wiki/Special:UserLogin?returnto=Domain:wikipedia.org' );
	await page.getByLabel( 'Username' ).fill( 'Alice' );
	await page.getByLabel( 'Password' ).fill( process.env.E2E_OWNER_PASSWORD );
	await page.getByRole( 'button', { name: 'Log in', exact: true } ).click();
	await expect( page ).toHaveURL( /\/wiki\/Domain:wikipedia\.org$/ );

	const before = await related( page );
	expect( before.map( ( c ) => [ c.id, c.rank ] ) ).toEqual( [ [ THEIRS, 'normal' ] ] );

	// The value says where it comes from, and what a change to it will do.
	const group = page.locator( '[data-region="statements/XDP8"]' );
	await group.getByRole( 'button', { name: 'Edit the values of related domain' } ).click();
	const editor = page.locator( '.ts-group-editor' );
	const note = editor.locator( '.ts-group-editor__foreign' );
	await expect( note ).toHaveText( /^This value comes from Internet Domains Wikibase\. You can change its rank here\./ );

	await editor.getByRole( 'button', { name: 'Cancel' } ).click();

	// The value's own menu says the same before it saves (19 §4.4).
	await group.getByRole( 'button', { name: /^Actions for related domain: / } ).click();
	await page.getByRole( 'menuitem', { name: 'Mark as deprecated…' } ).click();
	const dialog = page.getByRole( 'dialog', { name: 'Mark as deprecated' } );
	await expect( dialog ).toContainText( 'This value comes from Internet Domains Wikibase. Saving corrects its rank on this wiki only.' );
	await dialog.getByRole( 'textbox', { name: /Reason for deprecation/ } ).fill( 'not so' );
	await expect( dialog ).toContainText( 'Replace here: this value comes from Internet Domains Wikibase.' );
	await dialog.getByRole( 'button', { name: 'Cancel', exact: true } ).click();
	await expect( dialog ).toHaveCount( 0 );
	await group.getByRole( 'button', { name: 'Edit the values of related domain' } ).click();

	// Its rank is corrected: the same statement, its rank ours.
	await editor.getByRole( 'combobox', { name: 'Rank, related domain 1' } ).click();
	await page.getByRole( 'option', { name: 'Best value' } ).click();
	await expect( note ).toHaveText( 'This value comes from Internet Domains Wikibase. Saving corrects its rank on this wiki only.' );
	expect( violations( await new AxeBuilder( { page } ).include( '.ts-group-editor' ).analyze() ) ).toEqual( [] );
	await editor.getByRole( 'button', { name: 'Save' } ).click();
	await expect( editor ).toHaveCount( 0 );
	const corrected = await related( page );
	expect( corrected.map( ( c ) => [ c.id, c.rank ] ) ).toEqual( [ [ THEIRS, 'preferred' ] ] );
	expect( corrected[ 0 ].mainsnak ).toEqual( before[ 0 ].mainsnak );
	await expect( group.getByText( 'Corrected here' ) ).toBeVisible();

	// Anything else is Replace here: a qualifier is a change to the statement.
	await group.getByRole( 'button', { name: 'Edit the values of related domain' } ).click();
	await editor.getByRole( 'button', { name: 'Add qualifier' } ).click();
	await pick( page, editor.getByRole( 'combobox', { name: 'Add qualifier', exact: true } ), 'note', 'note' );
	await editor.getByRole( 'textbox', { name: 'note' } ).fill( 'as we have it' );
	await expect( note ).toHaveText( /^Replace here: this value comes from Internet Domains Wikibase\. Saving hides it on this wiki/ );
	expect( violations( await new AxeBuilder( { page } ).include( '.ts-group-editor' ).analyze() ) ).toEqual( [] );
	await editor.getByRole( 'button', { name: 'Save' } ).click();
	await expect( editor ).toHaveCount( 0 );

	const replaced = await related( page );
	expect( replaced ).toHaveLength( 1 );
	expect( replaced[ 0 ].id ).not.toBe( THEIRS );
	expect( replaced[ 0 ].mainsnak.datavalue ).toEqual( before[ 0 ].mainsnak.datavalue );
	expect( replaced[ 0 ].qualifiers.P12[ 0 ].datavalue.value ).toBe( 'as we have it' );
	await expect( group ).toContainText( 'as we have it' );

	// The wiki's own statement is edited in place, with nothing said about a source.
	await group.getByRole( 'button', { name: 'Edit the values of related domain' } ).click();
	await expect( editor ).toBeVisible();
	await expect( note ).toHaveCount( 0 );
	await editor.getByRole( 'button', { name: 'Cancel' } ).click();

	// A mirrored term is corrected the same way: the wiki's own label is shown over it.
	await page.getByRole( 'button', { name: 'Edit the label, description and aliases' } ).click();
	await expect( page.getByLabel( 'Label', { exact: true } ) ).toHaveValue( 'Wikipedia' );
	await page.getByLabel( 'Label', { exact: true } ).fill( 'Wikipedia, as we call it' );
	await page.getByRole( 'button', { name: 'Save' } ).click();
	await expect( page.locator( '.ts-terms-editor' ) ).toHaveCount( 0 );
	await expect( page.getByRole( 'heading', { level: 1 } ) ).toHaveText( 'Wikipedia, as we call it' );
} );

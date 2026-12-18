// An entity ID typed in full into a lookup: a local or prefixed item or property ID
// (`Q5`, `P31`, `WDP854`), as the search offers it when no label matches.

const FULL_ID = /^[A-Z]{0,3}[PQ]\d+$/;

/**
 * The ID `text` names in full.
 *
 * @param text What was typed.
 * @return The ID, or null when the text is not one.
 */
export function typedId( text: string ): string | null {
	const t = text.trim();
	return FULL_ID.test( t ) ? t : null;
}

/** A search hit, as far as naming it goes. */
export interface Named {
	id: string;
	label: string;
}

/**
 * The one hit whose label is `text`, ignoring case and the space around it: an entity
 * named in full without being chosen from the menu (0106 A14; 21 §6.7). An alias does
 * not name one, and neither does a label two of the hits share.
 *
 * @param text What was typed.
 * @param hits What the search found for it.
 * @return The hit, or null when the text names none or more than one.
 */
export function namedHit<T extends Named>( text: string, hits: T[] ): T | null {
	const wanted = text.trim().toLowerCase();
	if ( !wanted ) {
		return null;
	}
	const same = hits.filter( ( h ) => h.label.trim().toLowerCase() === wanted );
	return same.length === 1 ? same[ 0 ] : null;
}

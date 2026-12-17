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

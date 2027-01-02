<template>
	<CdxLookup
		v-model:selected="selected"
		v-model:input-value="text"
		:menu-items="items"
		:disabled="disabled"
		:aria-label="label"
		:placeholder="placeholder"
		@input="search"
		@update:selected="pick"
	/>
</template>

<script setup lang="ts">
// An entity picker over the API's wbsearchentities: items or properties, by label or
// alias, in the interface language and its fallbacks; an ID typed in full also matches.
// With `acceptTyped`, an ID typed in full counts as picked without choosing it from the
// menu, for a form that only records the ID; a picker that acts on its pick at once
// leaves it off, so that typing `P31` does not stop at `P3`.
// With `acceptLabel`, a label typed in full counts as picked in the same way, when the
// search finds one entity of that label (0106 A14; 21 §6.7); so does text the form
// already held in place of an ID, which is looked up when the picker is made.
import { onMounted, ref, watch } from 'vue';
import { CdxLookup } from '@wikimedia/codex';
import type { MenuItemData } from '@wikimedia/codex';
import type { Api } from './api';
import { namedHit, typedId } from './typed';

const props = defineProps<{
	api: Api;
	lang: string;
	type: string;
	label: string;
	placeholder?: string;
	initialId?: string;
	initialLabel?: string;
	disabled?: boolean;
	acceptTyped?: boolean;
	acceptLabel?: boolean;
}>();

const emit = defineEmits<{
	pick: [ id: string, label: string ];
}>();

// What the form held when it is not an ID: text to look up, not an entity already picked.
const unresolved = !!props.acceptLabel && !!props.initialId && !props.initialLabel &&
	typedId( props.initialId.toUpperCase() ) === null;
const selected = ref<string | null>( unresolved ? null : props.initialId || null );
const text = ref( props.initialLabel || props.initialId || '' );
const items = ref<MenuItemData[]>( [] );
let latest = 0;

// The entity the text named when it was last emitted as named, so that editing the
// label away clears the pick.
let named: string | null = null;

function name( hit: { id: string; label: string } | null ): void {
	if ( !props.acceptLabel || selected.value !== null ) {
		return;
	}
	if ( hit !== null && hit.id !== named ) {
		named = hit.id;
		emit( 'pick', hit.id, hit.label );
	} else if ( hit === null && named !== null ) {
		named = null;
		emit( 'pick', '', '' );
	}
}

async function search( value: string ): Promise<void> {
	const query = value.trim();
	latest++;
	const mine = latest;
	if ( !query ) {
		items.value = [];
		name( null );
		return;
	}
	try {
		const body = await props.api.get( {
			action: 'wbsearchentities',
			search: query,
			language: props.lang,
			type: props.type,
			limit: 10
		} );
		if ( mine !== latest ) {
			return;
		}
		const hits = ( body.search ?? [] ) as {
			id: string;
			display?: { label?: { value: string }; description?: { value: string } };
			match?: { type: string };
		}[];
		const found: MenuItemData[] = hits.map( ( h ) => ( {
			value: h.id,
			label: h.display?.label?.value ?? h.id,
			description: h.display?.description?.value ?? null,
			supportingText: h.id
		} ) );
		// The search finds an entity by its ID, and by one merged into it, which is then not
		// offered beside it.
		const byId = hits.some( ( h ) => h.match?.type === 'entityId' );
		if ( typedId( query ) === query && !byId && !found.some( ( f ) => f.value === query ) ) {
			found.unshift( { value: query, label: query } );
		}
		items.value = found;
		name( namedHit( query, found.map( ( f ) => ( { id: String( f.value ), label: f.label ?? '' } ) ) ) );
	} catch {
		items.value = [];
	}
}

// The ID the text named when it was last emitted as typed, so that editing it away
// clears the pick.
let typed: string | null = null;

watch( text, ( value ) => {
	if ( !props.acceptTyped || selected.value !== null ) {
		return;
	}
	const id = typedId( value );
	if ( id !== null && id !== typed ) {
		typed = id;
		emit( 'pick', id, id );
	} else if ( id === null && typed !== null ) {
		typed = null;
		emit( 'pick', '', '' );
	}
} );

function pick( value: string | number | null ): void {
	named = null;
	if ( value === null ) {
		// Editing a picked entry clears it, unless what is left is an ID typed in full.
		const id = props.acceptTyped ? typedId( text.value ) : null;
		typed = id;
		emit( 'pick', id ?? '', id ?? '' );
		return;
	}
	typed = null;
	const item = items.value.find( ( i ) => i.value === value );
	emit( 'pick', String( value ), item?.label ?? String( value ) );
}

onMounted( () => {
	if ( unresolved ) {
		search( text.value );
	}
} );
</script>

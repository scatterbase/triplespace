<!-- eslint-disable vue/no-mutating-props -->
<template>
	<div
		class="ts-statement-editor"
		:class="{ 'ts-statement-editor--removed': row.removed, 'ts-statement-editor--bare': bare }">
		<template v-if="row.removed && !bare">
			<p class="ts-statement-editor__removed">
				{{ removedNote ?? t( 'ts-edit-removed' ) }}
			</p>
			<CdxButton
				type="button"
				:disabled="disabled"
				@click="row.removed = false">
				{{ t( 'ts-edit-undo-remove' ) }}
			</CdxButton>
		</template>
		<template v-else>
			<SnakEditor
				v-if="!bare"
				class="ts-statement-editor__main"
				:row="row.main"
				:legend="`${ propertyLabel } ${ position }`"
				:data="data"
				:api="api"
				:labels="labels"
				:disabled="disabled"
			>
				<CdxSelect
					v-model:selected="row.rank"
					class="ts-statement-editor__rank"
					:menu-items="ranks"
					:disabled="disabled"
					:aria-label="`${ t( 'ts-edit-rank' ) }, ${ propertyLabel } ${ position }`"
				/>
				<CdxButton
					type="button"
					action="destructive"
					weight="quiet"
					:disabled="disabled"
					@click="row.removed = true"
				>
					{{ t( 'ts-edit-remove-value' ) }}
				</CdxButton>
			</SnakEditor>

			<div
				v-if="reasonRows.length > 0"
				class="ts-statement-editor__section ts-statement-editor__reason">
				<p class="ts-statement-editor__heading">
					{{ t( 'ts-edit-reason' ) }}
				</p>
				<SnakEditor
					v-for="i in reasonRows"
					:key="i"
					:row="row.qualifiers[ i ]"
					:legend="`${ t( 'ts-edit-reason' ) }, ${ propertyLabel } ${ position }`"
					:data="data"
					:api="api"
					:labels="labels"
					:disabled="disabled"
				/>
			</div>

			<div class="ts-statement-editor__section">
				<p class="ts-statement-editor__heading">
					{{ t( 'ts-edit-qualifiers' ) }}
				</p>
				<SnakEditor
					v-for="i in qualifierRows"
					:key="i"
					:row="row.qualifiers[ i ]"
					:legend="name( row.qualifiers[ i ].property )"
					:data="data"
					:api="api"
					:labels="labels"
					:disabled="disabled"
				>
					<CdxButton
						type="button"
						weight="quiet"
						:disabled="disabled"
						:aria-label="removeName( i )"
						@click="row.qualifiers.splice( i, 1 )"
					>
						{{ t( 'ts-edit-remove' ) }}
					</CdxButton>
				</SnakEditor>
				<PropertyPicker
					:data="data"
					:api="api"
					:action="t( 'ts-edit-add-qualifier' )"
					:disabled="disabled"
					@chosen="addQualifier"
				/>
			</div>

			<div class="ts-statement-editor__section">
				<p class="ts-statement-editor__heading">
					{{ t( 'ts-edit-references' ) }}
				</p>
				<CdxCheckbox
					v-if="shared && !row.original"
					:model-value="row.shared !== undefined"
					:disabled="disabled"
					@update:model-value="share"
				>
					{{ t( 'ts-edit-same-as-others' ) }}
				</CdxCheckbox>
				<div
					v-for="( r, ri ) in row.references"
					:key="ri"
					class="ts-statement-editor__reference"
				>
					<SnakEditor
						v-for="( s, si ) in r.snaks"
						:key="si"
						:row="s"
						:legend="name( s.property )"
						:data="data"
						:api="api"
						:labels="labels"
						:disabled="disabled"
					>
						<CdxButton
							type="button"
							weight="quiet"
							:disabled="disabled"
							:aria-label="t( 'ts-edit-remove-snak', name( s.property ) )"
							@click="r.snaks.splice( si, 1 )"
						>
							{{ t( 'ts-edit-remove' ) }}
						</CdxButton>
					</SnakEditor>
					<div class="ts-statement-editor__actions">
						<PropertyPicker
							:data="data"
							:api="api"
							:action="t( 'ts-edit-add-reference-snak' )"
							:disabled="disabled"
							@chosen="( p, dt, l ) => addToReference( ri, p, dt, l )"
						/>
						<CdxButton
							type="button"
							action="destructive"
							weight="quiet"
							:disabled="disabled"
							@click="row.references.splice( ri, 1 )"
						>
							{{ t( 'ts-edit-remove-reference' ) }}
						</CdxButton>
					</div>
				</div>
				<PropertyPicker
					:data="data"
					:api="api"
					:action="t( 'ts-edit-add-reference' )"
					:disabled="disabled"
					@chosen="addReference"
				/>
			</div>
		</template>
	</div>
</template>

<script setup lang="ts">
// One statement in the group editor: its value and rank, its qualifiers and its
// sources, each of which can be added or removed. The row is the group editor's
// reactive state, which this component edits in place.
/* eslint-disable vue/no-mutating-props */
import { computed } from 'vue';
import { CdxButton, CdxCheckbox, CdxSelect } from '@wikimedia/codex';
import type { Api } from './api';
import { msg } from './data';
import type { EditData } from './data';
import PropertyPicker from './PropertyPicker.vue';
import SnakEditor from './SnakEditor.vue';
import { newSnak } from './statements';
import type { Reference, StatementRow } from './statements';

const props = defineProps<{
	row: StatementRow;
	position: number;
	propertyLabel: string;
	data: EditData;
	api: Api;
	labels: Record<string, string>;
	disabled?: boolean;
	/**
	 * In the grid layout: only what the row's cells do not hold, which is its other
	 * qualifiers, its reason and its sources.
	 */
	bare?: boolean;
	/** The qualifier properties the grid's columns hold, which are not listed again. */
	skip?: string[];
	/** The properties that play `deprecation-reason`. */
	reasons?: string[];
	/** What a removed value's place says, where it is not the usual. */
	removedNote?: string;
	/** The source every other value cites, which a new value takes unless unchecked. */
	shared?: Reference | null;
}>();

const t = ( key: string, ...params: string[] ): string => msg( props.data, key, ...params );
const name = ( id: string ): string => props.labels[ id ] ?? id;
const removeName = ( i: number ): string => t(
	'ts-edit-remove-snak', name( props.row.qualifiers[ i ].property )
);
const isReason = ( property: string ): boolean => ( props.reasons ?? [] ).includes( property );
const deprecated = computed( () => props.row.rank === 'deprecated' );
const indices = ( keep: typeof isReason ): number[] => props.row.qualifiers
	.map( ( q, i ) => ( keep( q.property ) ? i : -1 ) )
	.filter( ( i ) => i >= 0 );
// A deprecated value's reason has its own place; a reason left on a value that is not
// deprecated is listed with the other qualifiers, where it can be removed.
const reasonRows = computed( () => ( deprecated.value ? indices( isReason ) : [] ) );
const qualifierRows = computed( () => indices( ( p ) => !( props.skip ?? [] ).includes( p ) &&
	!( deprecated.value && isReason( p ) ) ) );

function share( on: boolean ): void {
	props.row.shared = on ? props.shared ?? undefined : undefined;
}
const ranks = computed( () => [
	{ value: 'preferred', label: t( 'ts-edit-rank-preferred' ) },
	{ value: 'normal', label: t( 'ts-edit-rank-normal' ) },
	{ value: 'deprecated', label: t( 'ts-edit-rank-deprecated' ) }
] );

function addQualifier( property: string, datatype: string, label: string ): void {
	props.labels[ property ] = label;
	props.row.qualifiers.push( newSnak( property, datatype ) );
}

function addReference( property: string, datatype: string, label: string ): void {
	props.labels[ property ] = label;
	props.row.references.push( { snaks: [ newSnak( property, datatype ) ] } );
}

function addToReference( index: number, property: string, datatype: string, label: string ): void {
	props.labels[ property ] = label;
	props.row.references[ index ].snaks.push( newSnak( property, datatype ) );
}
</script>

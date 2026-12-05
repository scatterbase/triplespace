<template>
	<form
		class="ts-group-editor"
		:class="{ 'ts-group-editor--grid': grid }"
		@submit.prevent="save"
		@keydown.esc="cancel">
		<h3 class="ts-group-editor__title">
			{{ propertyLabel }}
		</h3>
		<div v-if="grid" class="ts-group-editor__scroll">
			<table class="ts-group-editor__grid">
				<caption class="ts-visually-hidden">
					{{ propertyLabel }}
				</caption>
				<thead>
					<tr>
						<th scope="col">
							{{ propertyLabel }}
						</th>
						<th
							v-for="c in columns"
							:key="c.property"
							scope="col">
							{{ name( c.property ) }}
						</th>
						<th scope="col">
							{{ t( 'ts-edit-rank' ) }}
						</th>
						<th scope="col">
							<span class="ts-visually-hidden">{{ t( 'ts-edit-row-actions' ) }}</span>
						</th>
					</tr>
				</thead>
				<tbody>
					<template v-for="( row, i ) in rows" :key="row.key">
						<tr v-if="row.removed" class="ts-group-editor__removed">
							<td :colspan="columns.length + 3">
								{{ removedNote( row ) }}
								<CdxButton
									type="button"
									:disabled="saving"
									@click="row.removed = false">
									{{ t( 'ts-edit-undo-remove' ) }}
								</CdxButton>
							</td>
						</tr>
						<template v-else>
							<tr>
								<td>
									<SnakEditor
										compact
										:row="row.main"
										:legend="`${ propertyLabel } ${ i + 1 }`"
										:data="data"
										:api="api"
										:labels="labels"
										:disabled="saving"
									/>
								</td>
								<td v-for="c in columns" :key="c.property">
									<SnakEditor
										v-for="( q, qi ) in cellsOf( row, c.property )"
										:key="qi"
										compact
										:row="q"
										:legend="cellName( c.property, i )"
										:data="data"
										:api="api"
										:labels="labels"
										:disabled="saving"
									/>
								</td>
								<td>
									<CdxSelect
										v-model:selected="row.rank"
										class="ts-statement-editor__rank"
										:menu-items="ranks"
										:disabled="saving"
										:aria-label="cellName( t( 'ts-edit-rank' ), i )"
									/>
								</td>
								<td class="ts-group-editor__row-actions">
									<CdxButton
										type="button"
										weight="quiet"
										:disabled="saving"
										:aria-expanded="row.open ? 'true' : 'false'"
										:aria-label="cellName( t( 'ts-edit-more' ), i )"
										@click="row.open = !row.open"
									>
										{{ t( 'ts-edit-more' ) }}
									</CdxButton>
									<CdxButton
										type="button"
										action="destructive"
										weight="quiet"
										:disabled="saving"
										:aria-label="cellName( t( 'ts-edit-remove-value' ), i )"
										@click="row.removed = true"
									>
										{{ t( 'ts-edit-remove-value' ) }}
									</CdxButton>
								</td>
							</tr>
							<tr v-if="row.foreign" class="ts-group-editor__foreign">
								<td :colspan="columns.length + 3">
									{{ foreignNote( row ) }}
								</td>
							</tr>
							<tr v-if="row.open" class="ts-group-editor__details">
								<td :colspan="columns.length + 3">
									<StatementEditor
										bare
										:row="row"
										:position="i + 1"
										:property-label="propertyLabel"
										:data="data"
										:api="api"
										:labels="labels"
										:skip="columns.map( ( c ) => c.property )"
										:reasons="reasons"
										:shared="shared"
										:disabled="saving"
									/>
								</td>
							</tr>
						</template>
					</template>
				</tbody>
			</table>
		</div>
		<ol v-else class="ts-group-editor__rows">
			<li v-for="( row, i ) in rows" :key="row.key">
				<StatementEditor
					:row="row"
					:position="i + 1"
					:property-label="propertyLabel"
					:data="data"
					:api="api"
					:labels="labels"
					:reasons="reasons"
					:shared="shared"
					:removed-note="removedNote( row )"
					:disabled="saving"
				/>
				<p v-if="row.foreign && !row.removed" class="ts-group-editor__foreign">
					{{ foreignNote( row ) }}
				</p>
			</li>
		</ol>
		<div class="ts-group-editor__add">
			<CdxButton
				type="button"
				:disabled="saving"
				@click="add">
				{{ t( 'ts-edit-add-value' ) }}
			</CdxButton>
			<CdxButton
				type="button"
				:disabled="saving"
				:aria-expanded="pasting ? 'true' : 'false'"
				@click="pasting = !pasting">
				{{ t( 'ts-edit-paste' ) }}
			</CdxButton>
			<PropertyPicker
				v-if="grid"
				:data="data"
				:api="api"
				:action="t( 'ts-edit-add-column' )"
				:disabled="saving"
				@chosen="addColumn"
			/>
		</div>
		<div v-if="pasting" class="ts-group-editor__paste">
			<CdxField>
				<template #label>
					{{ t( 'ts-edit-paste-label', pasteColumns ) }}
				</template>
				<CdxTextArea
					v-model="pasted"
					class="ts-group-editor__paste-text"
					rows="4"
					:disabled="saving || parsing"
				/>
			</CdxField>
			<CdxMessage v-if="pasteProblems.length > 0" type="error">
				<ul class="ts-group-editor__problems">
					<li v-for="( p, pi ) in pasteProblems" :key="pi">
						{{ p }}
					</li>
				</ul>
			</CdxMessage>
			<div class="ts-group-editor__actions">
				<CdxButton
					type="button"
					:disabled="saving || parsing"
					@click="addPasted">
					{{ t( 'ts-edit-paste-add' ) }}
				</CdxButton>
			</div>
		</div>
		<CdxMessage v-if="problem" type="error">
			{{ problem }}
		</CdxMessage>
		<div class="ts-group-editor__actions">
			<CdxButton
				type="submit"
				action="progressive"
				weight="primary"
				:disabled="saving"
			>
				{{ saving ? t( 'ts-edit-saving' ) : t( 'ts-edit-save' ) }}
			</CdxButton>
			<CdxButton
				v-if="conflict"
				type="button"
				:disabled="saving"
				@click="emit( 'restart' )"
			>
				{{ t( 'ts-edit-reload' ) }}
			</CdxButton>
			<CdxButton
				type="button"
				:disabled="saving"
				@click="cancel">
				{{ t( 'ts-edit-cancel' ) }}
			</CdxButton>
		</div>
	</form>
</template>

<script setup lang="ts">
// A statement group's editor (ADR 0003 §8): every value of one property, with its rank,
// qualifiers and sources, and new values, saved together as one wbeditentity with
// baserevid. The group keeps its order; removed values go with the same revision.
//
// The group keeps its shape. A Table is edited as a grid: a row to a value, a column to
// each qualifier the values mostly have, and the rest of a value (its other qualifiers,
// its sources, its reason when deprecated) under the row. In every shape **Add value**
// predicts the row: a cell for each column, the first carrying over the row above, a
// series ordinal counting on, and the source the other values share. **Paste rows** adds
// rows from a spreadsheet, cells in column order.
import { computed, onMounted, reactive, ref, watch } from 'vue';
import { CdxButton, CdxField, CdxMessage, CdxSelect, CdxTextArea } from '@wikimedia/codex';
import { ApiError } from './api';
import type { Api } from './api';
import { msg } from './data';
import type { EditData } from './data';
import PropertyPicker from './PropertyPicker.vue';
import SnakEditor from './SnakEditor.vue';
import StatementEditor from './StatementEditor.vue';
import {
	claimsEdit, fillColumns, foreignChange, formOfText, isEmptyForm, newRow, newSnak, pastedRows,
	predictedRow, rowOf,
	sharedReference, syncReason
} from './statements';
import type { Column, SnakRow, Statement, StatementRow } from './statements';
import { entityType, isInvalid, kindOf, snakOf } from './values';

const props = defineProps<{
	data: EditData;
	api: Api;
	conceptBase: string;
	property: string;
	propertyLabel: string;
	datatype: string;
	statements: Statement[];
	labels: Record<string, string>;
	datatypes: Record<string, string>;
	lastrevid: number;
	/** The statements another source owns: what the source is called, by statement ID. */
	foreign?: Record<string, string>;
	/** The shape the group is drawn in: `table`, `list`, … */
	shape?: string;
	/** A Table's columns, as the page draws them: qualifier properties, in order. */
	columns?: string[];
}>();

const emit = defineEmits<{
	saved: [];
	cancel: [];
	restart: [];
}>();

const t = ( key: string, ...params: string[] ): string => msg( props.data, key, ...params );
const cx = { conceptBase: props.conceptBase, datatypes: props.datatypes };
const roles = props.data.roles ?? {};
const labels = reactive( { ...props.labels } );
const name = ( id: string ): string => labels[ id ] ?? id;
// What a control in the grid is called: its column, then the value it belongs to.
const cellName = ( what: string, i: number ): string => `${ name( what ) }, ${ props.propertyLabel } ${ i + 1 }`;
const cellsOf = ( row: StatementRow, property: string ): SnakRow[] => row.qualifiers
	.filter( ( q ) => q.property === property );
const columns = reactive<Column[]>( ( props.columns ?? [] )
	.filter( ( p ) => !( roles[ 'deprecation-reason' ] ?? [] ).includes( p ) )
	.map( ( p ) => ( { property: p, datatype: props.datatypes[ p ] ?? 'string' } ) ) );
const grid = props.shape === 'table' && columns.length > 0;
const shared = sharedReference( props.statements );
// The property a reason is written with: the first one bound to the role that the wiki
// holds as a property.
const reasons = roles[ 'deprecation-reason' ] ?? [];
const reasonProperty = reasons.find( ( p ) => props.datatypes[ p ] !== undefined );
const reason: Column | null = reasonProperty ?
	{ property: reasonProperty, datatype: props.datatypes[ reasonProperty ] } :
	null;
const rows = reactive<StatementRow[]>( props.statements.map( ( s ) => rowOf( s, cx ) ) );
if ( rows.length === 0 ) {
	rows.push( newRow( props.property, props.datatype ) );
}
for ( const row of rows ) {
	row.foreign = row.id === undefined ? undefined : props.foreign?.[ row.id ];
}
for ( const row of rows ) {
	if ( grid ) {
		fillColumns( row, columns );
	}
	syncReason( row, reason, reasons );
}
const saving = ref( false );
const problem = ref( '' );
const conflict = ref( false );
const pasting = ref( false );
const parsing = ref( false );
const pasted = ref( '' );
const pasteProblems = ref<string[]>( [] );
const ranks = computed( () => [
	{ value: 'preferred', label: t( 'ts-edit-rank-preferred' ) },
	{ value: 'normal', label: t( 'ts-edit-rank-normal' ) },
	{ value: 'deprecated', label: t( 'ts-edit-rank-deprecated' ) }
] );
const pasteColumns = computed( () => [ props.propertyLabel ]
	.concat( columns.map( ( c ) => name( c.property ) ) )
	.join( ', ' ) );

// A value marked deprecated is asked for its reason, which the grid keeps under the row.
watch( () => rows.map( ( r ) => r.rank ), ( now, before ) => {
	rows.forEach( ( row, i ) => {
		syncReason( row, reason, reasons );
		if ( grid && reason && now[ i ] === 'deprecated' && before[ i ] !== 'deprecated' ) {
			row.open = true;
		}
	} );
} );

// What saving does to a value another source owns (19 §4.7): said under the value, and
// said again as it changes.
function foreignNote( row: StatementRow ): string {
	const from = row.foreign ?? '';
	switch ( foreignChange( row, cx ) ) {
		case 'rank':
			return t( 'ts-edit-foreign-rank', from );
		case 'replace':
			return t( 'ts-edit-foreign-replace', from );
		default:
			return t( 'ts-edit-foreign', from );
	}
}

function removedNote( row: StatementRow ): string {
	return row.foreign && row.original ?
		t( 'ts-edit-foreign-removed', row.foreign ) :
		t( 'ts-edit-removed' );
}

onMounted( () => {
	document.querySelector<HTMLElement>( '.ts-group-editor input, .ts-group-editor button' )?.focus();
} );

function add(): void {
	const row = predictedRow( props.property, props.datatype, rows, columns, roles, shared );
	// The shared source is under the row, where "Same as the other values" unchecks it.
	row.open = grid && shared !== null;
	rows.push( row );
}

function addColumn( property: string, datatype: string, label: string ): void {
	labels[ property ] = label;
	if ( !columns.some( ( c ) => c.property === property ) ) {
		columns.push( { property, datatype } );
	}
	rows.forEach( ( row ) => fillColumns( row, columns ) );
}

/**
 * The entity a pasted cell names: its ID as written, or the one entity of the type whose
 * label is the cell's text.
 *
 * @param text The cell
 * @param type `item` or `property`
 * @return The ID and its label, or the message key that says why there is none
 */
async function entityOf(
	text: string,
	type: string
): Promise<{ id: string; label: string } | string> {
	if ( /^[A-Z]{0,3}[A-Z]\d+$/.test( text ) ) {
		return { id: text, label: labels[ text ] ?? text };
	}
	const body = await props.api.get( {
		action: 'wbsearchentities',
		search: text,
		language: props.data.lang,
		type,
		limit: 10
	} );
	type Hit = { id: string; display?: { label?: { value: string } } };
	const hits = ( ( body.search ?? [] ) as Hit[] )
		.filter( ( h ) => ( h.display?.label?.value ?? '' ).toLowerCase() === text.toLowerCase() );
	if ( hits.length === 1 ) {
		return { id: hits[ 0 ].id, label: hits[ 0 ].display?.label?.value ?? text };
	}
	return hits.length === 0 ? 'ts-edit-paste-no-match' : 'ts-edit-paste-ambiguous';
}

/**
 * Fills a cell from pasted text.
 *
 * @param cell The cell
 * @param text The text
 * @return The message key of what is wrong with it, or null
 */
async function fill( cell: SnakRow, text: string ): Promise<string | null> {
	const form = formOfText( text, cell.datatype, props.data.lang );
	if ( !form ) {
		return 'ts-edit-unsupported';
	}
	if ( form.snaktype === 'value' && kindOf( cell.datatype ) === 'entity' ) {
		const found = await entityOf( text, entityType( cell.datatype ) );
		if ( typeof found === 'string' ) {
			return found;
		}
		form.id = found.id;
		labels[ found.id ] = found.label;
	}
	const built = snakOf( form, cell.property, cell.datatype, cx.conceptBase );
	if ( isInvalid( built ) ) {
		return built.problem;
	}
	cell.form = form;
	return null;
}

async function addPasted(): Promise<void> {
	pasteProblems.value = [];
	parsing.value = true;
	const built: StatementRow[] = [];
	const problems: string[] = [];
	try {
		for ( const [ li, cells ] of pastedRows( pasted.value ).entries() ) {
			const say = ( ci: number, key: string ): void => {
				const [ line, column ] = [ String( li + 1 ), String( ci + 1 ) ];
				problems.push( t( 'ts-edit-paste-problem', line, column, t( key ) ) );
			};
			if ( cells.length > columns.length + 1 ) {
				say( columns.length + 1, 'ts-edit-paste-too-many' );
				continue;
			}
			const row = newRow( props.property, props.datatype );
			for ( const [ ci, text ] of cells.entries() ) {
				if ( text === '' ) {
					if ( ci === 0 ) {
						say( 0, 'ts-edit-need-value' );
					}
					continue;
				}
				let cell = row.main;
				if ( ci > 0 ) {
					const c = columns[ ci - 1 ];
					cell = { ...newSnak( c.property, c.datatype ), optional: true };
				}
				const wrong = await fill( cell, text );
				if ( wrong ) {
					say( ci, wrong );
				} else if ( ci > 0 ) {
					row.qualifiers.push( cell );
				}
			}
			if ( grid ) {
				fillColumns( row, columns );
			}
			if ( shared ) {
				row.shared = shared;
			}
			built.push( row );
		}
	} catch ( e ) {
		problems.push( t( 'ts-edit-failed', e instanceof Error ? e.message : String( e ) ) );
	} finally {
		parsing.value = false;
	}
	if ( problems.length > 0 ) {
		pasteProblems.value = problems;
		return;
	}
	// The empty row a new group starts with gives way to the pasted ones.
	const only = rows.length === 1 ? rows[ 0 ] : null;
	if ( built.length > 0 && only && !only.original && isEmptyForm( only.main.form ) ) {
		rows.splice( 0, 1 );
	}
	rows.push( ...built );
	pasted.value = '';
	pasting.value = false;
}

function cancel(): void {
	if ( !saving.value ) {
		emit( 'cancel' );
	}
}

async function save(): Promise<void> {
	problem.value = '';
	conflict.value = false;
	const edit = claimsEdit( rows, cx );
	if ( 'problem' in edit ) {
		const n = rows.findIndex( ( r ) => r.key === edit.key ) + 1;
		problem.value = `${ props.propertyLabel } ${ n }: ${ t( edit.problem ) }`;
		return;
	}
	if ( !edit.changed ) {
		emit( 'cancel' );
		return;
	}
	saving.value = true;
	try {
		await props.api.write( {
			action: 'wbeditentity',
			id: props.data.id,
			baserevid: props.lastrevid,
			data: JSON.stringify( { claims: edit.claims } )
		} );
		emit( 'saved' );
	} catch ( e ) {
		if ( e instanceof ApiError && e.code === 'editconflict' ) {
			conflict.value = true;
			problem.value = t( 'ts-edit-conflict' );
		} else if ( e instanceof ApiError && e.code === 'ts-foreign-statement' ) {
			// A value became another source's after the editor opened.
			conflict.value = true;
			problem.value = t( 'ts-edit-foreign-stale' );
		} else {
			problem.value = t( 'ts-edit-failed', e instanceof Error ? e.message : String( e ) );
		}
	} finally {
		saving.value = false;
	}
}
</script>

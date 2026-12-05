<template>
	<span class="ts-value-menu__open">
		<button
			ref="toggle"
			type="button"
			class="cdx-button cdx-button--weight-quiet ts-value-menu__button"
			aria-haspopup="menu"
			:aria-expanded="expanded ? 'true' : 'false'"
			:aria-label="label"
			:disabled="saving"
			@click="expanded ? close() : show()"
			@keydown.down.prevent="show"
		>
			⋯
		</button>
		<ul
			v-if="expanded"
			ref="list"
			class="ts-value-menu__items"
			role="menu"
			:aria-label="label"
			@keydown.esc.stop="close( true )"
			@keydown.down.prevent="move( 1 )"
			@keydown.up.prevent="move( -1 )"
			@focusout="left"
		>
			<li
				v-for="item in items"
				:key="item.value"
				role="none">
				<button
					type="button"
					role="menuitem"
					class="ts-value-menu__item"
					@click="choose( item.value )">
					{{ item.label }}
				</button>
			</li>
		</ul>
		<CdxMessage
			v-if="problem && !asking"
			type="error"
			class="ts-value-menu__problem">
			{{ problem }}
		</CdxMessage>
		<CdxDialog
			v-model:open="asking"
			class="ts-value-menu__dialog"
			:title="t( 'ts-edit-deprecate-title' )"
			:use-close-button="true"
			:close-button-label="t( 'ts-edit-close' )"
			:primary-action="{
				label: saving ? t( 'ts-edit-saving' ) : t( 'ts-edit-save' ),
				actionType: 'progressive',
				disabled: saving
			}"
			:default-action="{ label: t( 'ts-edit-cancel' ), disabled: saving }"
			@primary="deprecate"
			@default="asking = false"
		>
			<p>{{ t( 'ts-edit-deprecate-intro', value ) }}</p>
			<SnakEditor
				v-if="reasonRow"
				:row="reasonRow"
				:legend="t( 'ts-edit-reason' )"
				:data="data"
				:api="api"
				:labels="labels"
				:disabled="saving"
			/>
			<p v-if="row.foreign" class="ts-group-editor__foreign">
				{{ foreignNote }}
			</p>
			<CdxMessage v-if="problem" type="error">
				{{ problem }}
			</CdxMessage>
		</CdxDialog>
	</span>
</template>

<script setup lang="ts">
// A value's menu on the page (ADR 0003 §4; docs/architecture/19 §4.4, §4.7): its rank is
// set from here. "Make this the best value" saves at once; "Mark as deprecated…" asks
// for a reason first, where a property plays `deprecation-reason`. Each is one
// `wbsetclaim`. On a value another source owns, the rank alone is corrected here; a
// reason is a qualifier, so giving one replaces the value here (19 §4.7), and the
// dialog says so before it is saved.
//
// The menu is the page's own markup, a button and a `menu` of `menuitem`s: Codex's menu
// button gives its items the `option` role inside a `menu`, which is not a valid tree.
import { computed, nextTick, onMounted, reactive, ref } from 'vue';
import { CdxDialog, CdxMessage } from '@wikimedia/codex';
import { ApiError } from './api';
import type { Api } from './api';
import { msg } from './data';
import type { EditData } from './data';
import SnakEditor from './SnakEditor.vue';
import { claimsEdit, foreignChange, rowOf, syncReason } from './statements';
import type { Column, Statement } from './statements';

const props = defineProps<{
	data: EditData;
	api: Api;
	/** The statement as the API has it now. */
	statement: Statement;
	/** What its source is called, when another source owns it. */
	foreign?: string;
	/** Whether another value of the group is already a best value. */
	hasBest: boolean;
	/** The menu button's name: the property and the value. */
	label: string;
	/** The value as the page shows it. */
	value: string;
	labels: Record<string, string>;
	datatypes: Record<string, string>;
	lastrevid: number;
}>();

const emit = defineEmits<{ saved: [] }>();

const t = ( key: string, ...params: string[] ): string => msg( props.data, key, ...params );
const cx = { conceptBase: props.data.conceptBase, datatypes: props.datatypes };
const reasons = props.data.roles?.[ 'deprecation-reason' ] ?? [];
const reasonProperty = reasons.find( ( p ) => props.datatypes[ p ] !== undefined );
const reason: Column | null = reasonProperty ?
	{ property: reasonProperty, datatype: props.datatypes[ reasonProperty ] } :
	null;
const row = reactive( { ...rowOf( props.statement, cx ), foreign: props.foreign } );
const labels = reactive( { ...props.labels } );
const toggle = ref<HTMLButtonElement | null>( null );
const list = ref<HTMLElement | null>( null );
const expanded = ref( false );
const asking = ref( false );
const saving = ref( false );
const problem = ref( '' );

const items = computed( () => [
	...( props.statement.rank === 'preferred' ? [] : [ {
		value: 'best',
		label: t( props.hasBest ? 'ts-edit-also-best' : 'ts-edit-make-best' )
	} ] ),
	...( props.statement.rank === 'deprecated' ? [] : [ {
		value: 'deprecate',
		label: t( 'ts-edit-mark-deprecated' )
	} ] )
] );
const reasonRow = computed( () => row.qualifiers.find( ( q ) => q.reason && !q.original ) );
const foreignNote = computed( () => t(
	foreignChange( row, cx ) === 'replace' ? 'ts-edit-foreign-replace' : 'ts-edit-foreign-rank',
	row.foreign ?? ''
) );

async function save(): Promise<void> {
	problem.value = '';
	const edit = claimsEdit( [ row ], cx );
	if ( 'problem' in edit ) {
		problem.value = t( edit.problem );
		return;
	}
	saving.value = true;
	try {
		// One statement that keeps its ID is a `wbsetclaim`; a value replaced here is a
		// removal and an addition, which only `wbeditentity` takes together.
		await props.api.write( edit.claims.length === 1 ? {
			action: 'wbsetclaim',
			claim: JSON.stringify( edit.claims[ 0 ] ),
			baserevid: props.lastrevid
		} : {
			action: 'wbeditentity',
			id: props.data.id,
			baserevid: props.lastrevid,
			data: JSON.stringify( { claims: edit.claims } )
		} );
		asking.value = false;
		emit( 'saved' );
	} catch ( e ) {
		problem.value = e instanceof ApiError && e.code === 'editconflict' ?
			t( 'ts-edit-conflict' ) :
			t( 'ts-edit-failed', e instanceof Error ? e.message : String( e ) );
	} finally {
		saving.value = false;
	}
}

const entries = (): HTMLElement[] => [
	...( list.value?.querySelectorAll<HTMLElement>( '[role="menuitem"]' ) ?? [] )
];

async function show(): Promise<void> {
	expanded.value = true;
	await nextTick();
	entries()[ 0 ]?.focus();
}

function close( refocus = false ): void {
	expanded.value = false;
	if ( refocus ) {
		toggle.value?.focus();
	}
}

function move( by: number ): void {
	const all = entries();
	const at = all.indexOf( document.activeElement as HTMLElement );
	all[ ( at + by + all.length ) % all.length ]?.focus();
}

// Focus leaving the menu closes it, as a click elsewhere or Tab does.
function left( e: FocusEvent ): void {
	const to = e.relatedTarget as Node | null;
	if ( !to || !( list.value?.contains( to ) || toggle.value === to ) ) {
		close();
	}
}

// The menu is made when its button is first used, so it opens as it appears.
onMounted( show );

function choose( action: string ): void {
	close( true );
	problem.value = '';
	if ( action === 'best' ) {
		row.rank = 'preferred';
		syncReason( row, reason, reasons );
		save();
	} else if ( action === 'deprecate' ) {
		row.rank = 'deprecated';
		syncReason( row, reason, reasons );
		asking.value = true;
	}
}

function deprecate(): void {
	save();
}
</script>

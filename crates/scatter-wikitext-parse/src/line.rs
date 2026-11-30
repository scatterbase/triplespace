// Copyright 2019 Fredrik Portström <https://portstrom.com>
// This is free software distributed under the terms specified in
// the file LICENSE at the top-level directory of this distribution.

pub fn parse_beginning_of_line(
	state: &mut crate::State,
	line_start_position: Option<usize>,
) {
	let mut has_line_break = false;
	'a: loop {
		match state.get_byte(state.scan_position) {
			None => {
				if line_start_position.is_none() {
					state.flushed_position = state.scan_position;
				}
				return;
			}
			Some(b'\t') => {
				state.scan_position += 1;
				loop {
					match state.get_byte(state.scan_position) {
						None | Some(b'\n') => continue 'a,
						Some(b'\t') | Some(b' ') => state.scan_position += 1,
						Some(_) => break 'a,
					}
				}
			}
			Some(b'\n') => {
				if has_line_break {
					state.warnings.push(crate::Warning {
						end: state.scan_position + 1,
						message: crate::WarningMessage::RepeatedEmptyLine,
						start: state.scan_position,
					});
				}
				has_line_break = true;
				state.scan_position += 1;
			}
			Some(b' ') => {
				state.scan_position += 1;
				let start_position = state.scan_position;
				loop {
					match state.get_byte(state.scan_position) {
						None => {
							// Fork: as at the end of the text above; without
							// this, text already flushed into a block before
							// a last line of spaces was flushed again after it.
							if line_start_position.is_none() {
								state.flushed_position = state.scan_position;
							}
							return;
						}
						Some(b'\n') => break,
						Some(b'\t') | Some(b' ') => state.scan_position += 1,
						Some(b'{')
							if state.get_byte(state.scan_position + 1)
								== Some(b'|') =>
						{
							crate::table::start_table(
								state,
								line_start_position,
							);
							return;
						}
						Some(_) => {
							if let Some(position) = line_start_position {
								let position =
									state.skip_whitespace_backwards(position);
								state.flush(position);
							}
							// Fork: the block starts at the space that makes it one;
							// it started at the first character after the spaces,
							// past the start of its own text.
							state.scan_position = start_position - 1;
							state.flushed_position = state.scan_position;
							state.push_open_node(
								crate::OpenNodeType::Preformatted,
								start_position,
							);
							return;
						}
					}
				}
			}
			Some(b'#') | Some(b'*') | Some(b':') | Some(b';') => {
				if let Some(position) = line_start_position {
					let position = state.skip_whitespace_backwards(position);
					state.flush(position);
				}
				state.flushed_position = state.scan_position;
				while crate::list::parse_list_item_start(state) {}
				crate::list::skip_spaces(state);
				return;
			}
			Some(b'-') => {
				if state.get_byte(state.scan_position + 1) == Some(b'-')
					&& state.get_byte(state.scan_position + 2) == Some(b'-')
					&& state.get_byte(state.scan_position + 3) == Some(b'-')
				{
					if let Some(position) = line_start_position {
						let position =
							state.skip_whitespace_backwards(position);
						state.flush(position);
					}
					let start = state.scan_position;
					state.scan_position += 4;
					while state.get_byte(state.scan_position) == Some(b'-') {
						state.scan_position += 1;
					}
					state.nodes.push(crate::Node::HorizontalDivider {
						end: state.scan_position,
						start,
					});
					while let Some(character) =
						state.get_byte(state.scan_position)
					{
						match character {
							b'\t' | b' ' => state.scan_position += 1,
							b'\n' => {
								state.scan_position += 1;
								state.skip_empty_lines();
								break;
							}
							_ => break,
						}
					}
					state.flushed_position = state.scan_position;
					return;
				}
				break;
			}
			Some(b'=') => {
				if let Some(position) = line_start_position {
					let position = state.skip_whitespace_backwards(position);
					state.flush(position);
				}
				crate::heading::parse_heading_start(state);
				return;
			}
			Some(b'{') => {
				if state.get_byte(state.scan_position + 1) == Some(b'|') {
					crate::table::start_table(state, line_start_position);
					return;
				}
				break;
			}
			Some(_) => break,
		}
	}
	match line_start_position {
		None => state.flushed_position = state.scan_position,
		Some(position) => {
			if has_line_break {
				let flush_position = state.skip_whitespace_backwards(position);
				state.flush(flush_position);
				state.nodes.push(crate::Node::ParagraphBreak {
					end: state.scan_position,
					start: position,
				});
				state.flushed_position = state.scan_position;
			}
		}
	}
}

pub fn parse_end_of_line(state: &mut crate::State) {
	match state.stack.last() {
		None => {
			let position = state.scan_position;
			state.scan_position += 1;
			parse_beginning_of_line(state, Some(position));
		}
		Some(crate::OpenNode {
			type_: crate::OpenNodeType::DefinitionList { .. },
			..
		})
		| Some(crate::OpenNode {
			type_: crate::OpenNodeType::OrderedList { .. },
			..
		})
		| Some(crate::OpenNode {
			type_: crate::OpenNodeType::UnorderedList { .. },
			..
		}) => {
			crate::list::parse_list_end_of_line(state);
		}
		Some(crate::OpenNode {
			type_: crate::OpenNodeType::ExternalLink { .. },
			..
		}) => {
			crate::external_link::parse_external_link_end_of_line(state);
		}
		Some(crate::OpenNode {
			type_: crate::OpenNodeType::Heading { .. },
			..
		}) => {
			crate::heading::parse_heading_end(state);
		}
		Some(crate::OpenNode {
			type_: crate::OpenNodeType::Link { .. },
			..
		})
		| Some(crate::OpenNode {
			type_: crate::OpenNodeType::Parameter { .. },
			..
		})
		| Some(crate::OpenNode {
			type_: crate::OpenNodeType::Tag { .. },
			..
		})
		| Some(crate::OpenNode {
			type_: crate::OpenNodeType::Template { .. },
			..
		}) => {
			state.scan_position += 1;
		}
		Some(crate::OpenNode {
			type_: crate::OpenNodeType::Preformatted,
			..
		}) => {
			parse_preformatted_end_of_line(state);
		}
		Some(crate::OpenNode {
			type_: crate::OpenNodeType::Table { .. },
			..
		}) => {
			crate::table::parse_table_end_of_line(state, true);
		}
	}
}

fn parse_preformatted_end_of_line(state: &mut crate::State) {
	if state.get_byte(state.scan_position + 1) == Some(b' ') {
		let mut position = state.scan_position + 2;
		loop {
			match state.get_byte(position) {
				None => break,
				Some(b'\t') | Some(b' ') => position += 1,
				Some(b'{') if state.get_byte(position + 1) == Some(b'|') => {
					break;
				}
				Some(b'|')
					if state.get_byte(position + 1) == Some(b'}')
						&& state.stack.len() > 1
						&& match state.stack.get(state.stack.len() - 2) {
							Some(crate::OpenNode {
								type_: crate::OpenNodeType::Table { .. },
								..
							}) => true,
							_ => false,
						} =>
				{
					break;
				}
				Some(_) => {
					let position = state.scan_position + 1;
					state.flush(position);
					state.scan_position += 2;
					state.flushed_position = state.scan_position;
					return;
				}
			}
		}
	}
	let open_node = state.stack.pop().unwrap();
	let position = state.skip_whitespace_backwards(state.scan_position);
	state.flush(position);
	// Fork: inside a table the block ends where its content does, before the
	// spaces and the line break after it, not after the line break. A cell,
	// caption or row ends there too, before the line break that precedes the next
	// table token, so a block that ended after it reached past the cell that
	// holds it. Its content may end after `position`: a line of spaces that
	// continued the block was flushed with its line break.
	let in_table = matches!(
		state.stack.last(),
		Some(crate::OpenNode {
			type_: crate::OpenNodeType::Table { .. },
			..
		})
	);
	state.scan_position += 1;
	let nodes = std::mem::replace(&mut state.nodes, open_node.nodes);
	let end = if in_table {
		nodes
			.last()
			.map_or(position, |n| position.max(crate::Positioned::end(n)))
	} else {
		// Fork: at the end of the text there is no line break to end after.
		state.scan_position.min(state.wiki_text.len())
	};
	state.nodes.push(crate::Node::Preformatted {
		end,
		nodes,
		start: open_node.start,
	});
	state.skip_empty_lines();
}

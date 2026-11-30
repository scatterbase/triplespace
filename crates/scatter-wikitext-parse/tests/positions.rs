// Fork: the positions the parser reports are consistent (0115 §5). Each node lies
// within the text, on character boundaries, after the node before it and inside its
// parent; a link's trail and a tag's content lie inside the node. Checked over the
// repository's wikitext samples and over random text, and by the fuzz target
// `wikitext_parse`, which carries the same checks.
#![allow(clippy::all, clippy::pedantic)]

mod check;

use check::check;
use scatter_wikitext_parse::{Configuration, ParseError};

fn samples() -> Vec<String> {
	let root = concat!(
		env!("CARGO_MANIFEST_DIR"),
		"/../../docs/samples/librarybase/parse/pages"
	);
	let mut out = vec![];
	let Ok(dirs) = std::fs::read_dir(root) else {
		return out;
	};
	let mut stack: Vec<std::path::PathBuf> =
		dirs.flatten().map(|d| d.path()).collect();
	while let Some(p) = stack.pop() {
		if p.is_dir() {
			stack.extend(
				std::fs::read_dir(&p).unwrap().flatten().map(|d| d.path()),
			);
		} else if p.extension().is_some_and(|e| e == "wiki") {
			out.push(std::fs::read_to_string(&p).unwrap());
		}
	}
	out
}

#[test]
fn samples_have_consistent_positions() {
	let c = Configuration::default();
	// The samples are in the Triplespace repository, not in the published package.
	let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/samples");
	if !std::path::Path::new(root).is_dir() {
		return;
	}
	let pages = samples();
	assert!(
		!pages.is_empty(),
		"the Librarybase samples are in docs/samples"
	);
	for t in &pages {
		let o = c.parse_without_timeout(t).unwrap();
		if let Err(e) = check(t, &o.nodes) {
			panic!("{e}\nin a page starting {:.80?}", t);
		}
	}
}

/// What stands in a table before its first row is moved out ahead of it, and a table
/// moved out that way may have had content moved out of it in turn. The nightly fuzz
/// run found the check reading that as an inconsistency (the first case, reduced from
/// its input): it took the next table for the one a node was moved out of.
#[test]
fn content_moved_out_of_nested_tables_has_consistent_positions() {
	let c = Configuration::default();
	for t in [
		"{|\nA\n{|\n|-\n| in\n|}\nB\n|-\n| x\n|}\n",
		"{|\nA\n{|\nC\n|-\n| in\n|}\nB\n|-\n| x\n|}\n",
		"{|\nA\n{|\nC\n{|\nD\n|-\n| deep\n|}\nE\n|-\n| in\n|}\nB\n|-\n| x\n|}\n",
		"{|\n{|\n|-\n| one\n|}\nA\n{|\n|-\n| two\n|}\n|-\n| x\n|}\n",
		"before\n{|\nA\n{|\n|-\n| in\n|}\nB\n|-\n| x\n|}\nafter\n",
	] {
		let o = c.parse_without_timeout(t).unwrap();
		if let Err(e) = check(t, &o.nodes) {
			panic!("{e}\nin {t:?}");
		}
	}
}

/// A preformatted block that is the last thing in a table cell ends where its text
/// does, inside the cell, which ends there too. It ended after its line break, past
/// its cell; the nightly fuzz run found it. Outside a table a block still ends after
/// its line break.
#[test]
fn a_preformatted_block_ends_inside_its_table_cell() {
	let c = Configuration::default();
	for t in [
		"{|\n|-\n| x\n\n pre\n|}\n",
		"{|\n|-\n| x\n pre\n|}\n",
		"{|\n|-\n|\n pre\n|}\n",
		"{|\n|-\n| x\n\n pre\n| y\n|}\n",
		"{|\n|-\n| x\n\n pre\n more\n|-\n| y\n|}\n",
		"{|\n|+ caption\n pre\n|-\n| y\n|}\n",
		"{|\n|-\n! h\n pre\n|}\n",
		"{|\n pre\n|-\n| y\n|}\n",
		"{|\n|-\n| x\n pre\nafter\n|}\n",
		// Spaces after the block's text: the cell ends before them, and so does the block.
		"{|\n|-\n| x\n pre \t\n! h\n|}\n",
		// A line of spaces continues the block, and its line break is the block's.
		"{|\n|-\n| x\n pre\n more\n \n|}\n",
	] {
		let o = c.parse_without_timeout(t).unwrap();
		if let Err(e) = check(t, &o.nodes) {
			panic!("{e}\nin {t:?}");
		}
	}
	let t = " pre\nafter\n";
	let o = c.parse_without_timeout(t).unwrap();
	assert!(
		matches!(
			o.nodes.first(),
			Some(scatter_wikitext_parse::Node::Preformatted {
				start: 0,
				end: 5,
				..
			})
		),
		"{:?}",
		o.nodes
	);
}

/// The check still refuses nodes out of order: content moved out of a table must lie
/// inside it and in order, and a node in its own place must follow the one before it.
#[test]
fn the_check_refuses_nodes_out_of_order() {
	let c = Configuration::default();
	let t = "{|\nA\n{|\n|-\n| in\n|}\nB\n|-\n| x\n|}\n";
	let mut nodes = c.parse_without_timeout(t).unwrap().nodes;
	assert_eq!(nodes.len(), 4, "A, the inner table, B, the outer table");
	// `B` before `A`: both were moved out of the outer table, in the wrong order.
	nodes.swap(0, 2);
	assert!(check(t, &nodes).is_err());
	// Two paragraphs swapped, with no table to have moved them.
	let t = "one\n\ntwo";
	let mut nodes = c.parse_without_timeout(t).unwrap().nodes;
	assert!(check(t, &nodes).is_ok());
	nodes.reverse();
	assert!(check(t, &nodes).is_err());
}

#[test]
fn random_text_has_consistent_positions() {
	let alphabet = [
		"{",
		"}",
		"[",
		"]",
		"|",
		"\n",
		"'",
		"<div>",
		"</div>",
		"a",
		" ",
		"=",
		"!",
		"-",
		"*",
		"#",
		":",
		";",
		"<nowiki>",
		"</nowiki>",
		"<!--",
		"-->",
		"{|",
		"|}",
		"|-",
		"|+",
		"http://x ",
		"<ref>",
		"</ref>",
		"<pre>",
		"</pre>",
		"&amp;",
		"é",
		"__TOC__",
		"#REDIRECT",
		"[[File:x|",
		"[[Category:y|",
	];
	let c = Configuration::default();
	let mut seed: u64 = 0x2545F4914F6CDD1D;
	let mut rnd = || {
		seed ^= seed << 13;
		seed ^= seed >> 7;
		seed ^= seed << 17;
		seed
	};
	let mut failures = vec![];
	for _ in 0..20_000 {
		let len = (rnd() as usize) % 24 + 1;
		let s: String = (0..len)
			.map(|_| alphabet[(rnd() as usize) % alphabet.len()])
			.collect();
		let o = c.parse_without_timeout(&s).unwrap();
		if let Err(e) = check(&s, &o.nodes) {
			failures.push(format!("{s:?}: {e}"));
		}
		// A parse stopped at its budget gives consistent output so far.
		if let Err(ParseError::BudgetExhausted { output, .. }) =
			c.parse_with_budget(&s, o.steps / 2)
		{
			if let Err(e) = check(&s, &output.nodes) {
				failures.push(format!("{s:?} stopped at {}: {e}", o.steps / 2));
			}
		}
	}
	assert!(
		failures.is_empty(),
		"{} of 20000 inputs:\n{}",
		failures.len(),
		failures[..failures.len().min(8)].join("\n")
	);
}

/// Tables with what the nightly fuzz run broke on: blocks that start with a space and
/// nested tables, in longer texts than `random_text_has_consistent_positions` makes.
/// Before the fixes these tests record, some of these inputs failed.
#[test]
fn random_tables_have_consistent_positions() {
	let alphabet = [
		"{|",
		"|}",
		"|-",
		"|",
		"!",
		"\n",
		"\n",
		"\n",
		"\n ",
		" ",
		"A",
		"b ",
		"[[",
		"]]",
		"{{",
		"}}",
		"'''",
		"|+",
		"||",
		"!!",
		"<br>",
		"*",
		"== h ==",
		"<div>",
		"</div>",
		"<!--",
		"-->",
		"\t",
		":",
		";",
		"#",
		"<pre>",
		"</pre>",
		"<nowiki>",
		"</nowiki>",
		"----",
	];
	let c = Configuration::default();
	let mut seed: u64 = 0xD1B54A32D192ED03;
	let mut rnd = || {
		seed ^= seed << 13;
		seed ^= seed >> 7;
		seed ^= seed << 17;
		seed
	};
	let mut failures = vec![];
	for _ in 0..30_000 {
		let len = (rnd() as usize) % 160 + 2;
		let s: String = (0..len)
			.map(|_| alphabet[(rnd() as usize) % alphabet.len()])
			.collect();
		let budget = (s.len() as u64).saturating_mul(64).max(1_000_000);
		let nodes = match c.parse_with_budget(&s, budget) {
			Ok(o) => o.nodes,
			Err(ParseError::BudgetExhausted { output, .. }) => output.nodes,
			Err(_) => continue,
		};
		if let Err(e) = check(&s, &nodes) {
			let tail = e.len().saturating_sub(100);
			failures.push(format!("{s:?}: …{}", &e[tail..]));
		}
	}
	assert!(
		failures.is_empty(),
		"{} of 30000 inputs:\n{}",
		failures.len(),
		failures[..failures.len().min(4)].join("\n")
	);
}

//! The closed query layer (09 §9.3; 0118 §4): the reads of `view` that the API crates
//! make, one function per question.
//!
//! No handler holds SQL on `view` or `log` (22 §1.2 rule 13): a statement that a handler
//! needs is a function here, in the crate that owns the tables, and `cargo xtask sql`
//! fails on one written anywhere else. The modules follow the tables:
//!
//! - [`pages`]: document pages, their redirects, links and text search;
//! - [`entities`]: entities, their terms and references;
//! - [`activity`]: records as the activity projection wrote them;
//! - [`actors`]: accounts, memberships, blocks and groups;
//! - [`threads`]: threads, talk pages and posts;
//! - [`files`]: file versions and blob counts;
//! - [`jobs`]: jobs and their rejected lines;
//! - [`registry`]: configuration and ACLs;
//! - [`addressing`]: how far the addressing projection has read.
//!
//! **What takes the viewer.** A lookup or a list that answers a principal takes the
//! viewer's index ([`crate::acl_read::Hidden`], which [`crate::acl_read::Viewer`] holds)
//! and applies it inside: a lookup returns what the viewer may read or nothing, and a list
//! is filtered in its SQL, so its limit and continuation count visible rows. The
//! predicates are written once: [`crate::home_stands`] and the index's parameters for
//! pages, [`entities::readable`] for entities, the feed's own for activity rows
//! ([`crate::feed`]).
//!
//! **What does not.** A function without the index says why in its own words. It is one
//! of three kinds: a write's read of its own target, which the write's check on the
//! target's chain decides; a read of a row's own columns for a caller that decides the
//! target's chain next, where the decision needs more than the index (a deleted page and
//! its deletion group, a thread and its home); or a read that is not on a principal's
//! behalf (a cache's frontier, a count for an operator's page).
//!
//! **What 0118 §4 asks that this does not do yet** (0118 A20). The functions take the
//! connection they run on, so a handler still holds one, and they take the viewer's index
//! where 09 §9.3 names the viewer. The section is therefore not claimed as built.

pub mod activity;
pub mod actors;
pub mod addressing;
pub mod entities;
pub mod files;
pub mod jobs;
pub mod pages;
pub mod registry;
pub mod threads;

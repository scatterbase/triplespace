//! The full view of one statement group (19 §4.3, *Large groups*): a page for one
//! property on one entity, `?property=P50` on the entity's own address, with every value
//! of the group as a row, a page of them at a time, sorted and filtered as the address
//! asks. It is one more reading of the entity, so it needs nothing of the API that the
//! entity page does not already fetch, and it works without JavaScript.
//!
//! | Parameter | Meaning |
//! |---|---|
//! | `property` | The group's property |
//! | `sort` | `value`, or a qualifier's property; absent for the order the group has on the page |
//! | `dir` | `desc` to reverse the sort |
//! | `filter` | Text a row must contain, in its value or a qualifier's, whatever the case |
//! | `limit`, `offset` | The page: 50 rows from the first unless given; at most 500 |

use std::cmp::Ordering;
use std::collections::BTreeMap;

use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::statement::{Rank, Snak, SnakKind, Statement};
use scatter_wikibase_model::value::DataValue;
use scatter_wikibase_shape::order::cmp_cells;
use scatter_wikibase_shape::{Group, Thresholds, classify};
use serde::Serialize;
use triplespace_ui_kit::choice::Choice;
use triplespace_ui_kit::controls::FormItem;
use triplespace_ui_kit::frame::title_url;

use super::Render;
use super::model::{
    CellContent, EndnotesModel, Grid, GridCell, GridRow, Link, Mark, Qualifier, Unit, Value,
};

/// Rows a page of the full view shows unless the address says otherwise.
pub const DEFAULT_LIMIT: usize = 50;
/// The most rows a page of the full view shows.
pub const MAX_LIMIT: usize = 500;

/// What a request asks of the full view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    /// The group's property.
    pub property: String,
    /// The column to sort by: `value`, or a qualifier's property.
    pub sort: Option<String>,
    /// Whether the sort is reversed.
    pub desc: bool,
    /// The text a row must contain; empty for every row.
    pub filter: String,
    /// The first row, from 0.
    pub offset: usize,
    /// The rows of a page.
    pub limit: usize,
}

impl Ask {
    /// The full view a query asks for, if it names a property.
    #[must_use]
    pub fn of(query: &BTreeMap<String, String>) -> Option<Self> {
        let property = query.get("property")?;
        let id = EntityId::parse(property).ok()?;
        let number = |name: &str| query.get(name).and_then(|v| v.trim().parse::<usize>().ok());
        Some(Self {
            property: id.as_str().to_string(),
            sort: query
                .get("sort")
                .map(|s| s.trim())
                .filter(|s| *s == "value" || EntityId::parse(s).is_ok())
                .map(str::to_string),
            desc: query.get("dir").is_some_and(|d| d == "desc"),
            filter: query
                .get("filter")
                .map(|f| f.trim().to_string())
                .unwrap_or_default(),
            offset: number("offset").unwrap_or(0),
            limit: number("limit")
                .filter(|n| *n > 0)
                .map_or(DEFAULT_LIMIT, |n| n.min(MAX_LIMIT)),
        })
    }

    /// The address of the page that starts at `offset`, keeping the sort and the filter.
    #[must_use]
    pub fn href(&self, title: &str, offset: usize) -> String {
        let mut q = String::new();
        let mut pair = |name: &str, value: &str| {
            if !q.is_empty() {
                q.push('&');
            }
            q.push_str(name);
            q.push('=');
            q.extend(percent_encoding::utf8_percent_encode(
                value,
                percent_encoding::NON_ALPHANUMERIC,
            ));
        };
        pair("property", &self.property);
        if let Some(sort) = &self.sort {
            pair("sort", sort);
        }
        if self.desc {
            pair("dir", "desc");
        }
        if !self.filter.is_empty() {
            pair("filter", &self.filter);
        }
        if self.limit != DEFAULT_LIMIT {
            pair("limit", &self.limit.to_string());
        }
        if offset > 0 {
            pair("offset", &offset.to_string());
        }
        format!("/wiki/{}?{q}", title_url(title))
    }
}

/// The address of a property's full view on the entity titled `title`.
#[must_use]
pub fn href(title: &str, property: &str) -> String {
    format!(
        "/wiki/{}?property={}",
        title_url(title),
        percent_encoding::utf8_percent_encode(property, percent_encoding::NON_ALPHANUMERIC)
    )
}

/// The form that filters and sorts, which works by `GET`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Form {
    /// The accessible name.
    pub label: String,
    /// The entity's title.
    pub title: String,
    /// The property.
    pub property: String,
    /// The controls.
    pub items: Vec<FormItem>,
    /// The submit button's text.
    pub apply: String,
}

/// The pager: the page before and the page after.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pager {
    /// The accessible name.
    pub label: String,
    /// The page before.
    pub previous: Option<Choice>,
    /// The page after.
    pub next: Option<Choice>,
}

/// The full view (`entity/full.html`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FullView {
    /// The property's ID.
    pub pid: String,
    /// The heading: the property, and that these are all of its values.
    pub heading: String,
    /// The property, linked.
    pub property: Link,
    /// The way back to the entity's statements, at this group.
    pub back: Choice,
    /// The filter and sort form.
    pub form: Form,
    /// Which values the page shows of how many, or that none match.
    pub summary: String,
    /// The rows; none where the group is empty or nothing matches.
    pub grid: Option<Grid>,
    /// The pager, where there is another page.
    pub pager: Option<Pager>,
    /// The references the rows of this page cite.
    pub endnotes: Option<EndnotesModel>,
}

/// A value as plain text, for the filter.
fn value_text(v: &Value) -> String {
    let unit = |u: &Unit| match u {
        Unit::Entity { link } => link_text(link),
        Unit::External { text, .. } | Unit::Plain { text } => text.clone(),
    };
    match v {
        Value::Special { text }
        | Value::ExternalId { text, .. }
        | Value::Media { text, .. }
        | Value::Code { text, .. }
        | Value::Text { text }
        | Value::Monolingual { text, .. }
        | Value::Time { text, .. }
        | Value::Plain { text } => text.clone(),
        Value::Url { href } => href.clone(),
        Value::Entity { link } => link_text(link),
        Value::Quantity {
            amount, unit: u, ..
        } => match u {
            Some(u) => format!("{amount} {}", unit(u)),
            None => amount.clone(),
        },
        Value::Coordinate { text, globe } => match globe {
            Some(g) => format!("{text} {}", unit(g)),
            None => text.clone(),
        },
    }
}

/// A link as plain text: its label and its ID, so that either finds it.
fn link_text(l: &Link) -> String {
    match &l.label {
        Some(label) => format!("{label} {}", l.id),
        None => l.id.clone(),
    }
}

/// Compares two cells as a reader sorts a column: entities by the labels they are shown
/// under, everything else as the shapes order values (0003 §3), an empty cell last.
fn cmp_shown(render: &Render<'_>, left: Option<&Snak>, right: Option<&Snak>) -> Ordering {
    let entity = |s: Option<&Snak>| match s.map(|s| &s.kind) {
        Some(SnakKind::Value(DataValue::EntityId(e))) => {
            let id = e.id.as_str();
            Some(
                render
                    .lookup
                    .label(id)
                    .map_or_else(|| id.to_string(), |(t, _)| t.to_lowercase()),
            )
        }
        _ => None,
    };
    match (entity(left), entity(right)) {
        (Some(x), Some(y)) => x.cmp(&y).then_with(|| cmp_cells(left, right)),
        _ => cmp_cells(left, right),
    }
}

impl Render<'_> {
    /// The link from a large group to its full view (19 §4.3), under the entity's title.
    pub(super) fn full_view_link(&self, property: &str) -> Choice {
        let title = super::page_title(self.entity.id.as_str(), self.entity.entity_type.name());
        Choice {
            href: href(&title, property),
            label: self.m.get("ts-full-view-open"),
            current: false,
        }
    }

    /// The full view of one group.
    // 0003 §3 (A23)
    #[must_use]
    #[allow(clippy::too_many_lines)] // one page's model, read top to bottom
    pub fn full_view_model(&self, ask: &Ask) -> FullView {
        let title = super::page_title(self.entity.id.as_str(), self.entity.entity_type.name());
        let property = ask.property.as_str();
        let st: &[Statement] = self
            .entity
            .statements
            .iter()
            .find(|(p, _)| p.as_str() == property)
            .map_or(&[][..], |(_, v)| v.as_slice());
        let dt = self.datatype_of(property, st);
        let g: Group = classify(st, dt.as_deref(), self.roles, &Thresholds::default());
        // Every value, as the group orders them on the page, the deprecated ones last.
        let mut rows: Vec<usize> = g.order.iter().chain(&g.deprecated).copied().collect();
        // Every qualifier any value has is a column, in the order they first appear.
        let mut columns: Vec<&EntityId> = Vec::new();
        for &i in &rows {
            for (k, _) in &st[i].qualifiers {
                if !columns.contains(&k) {
                    columns.push(k);
                }
            }
        }
        let sort = ask
            .sort
            .as_deref()
            .filter(|s| *s == "value" || columns.iter().any(|k| k.as_str() == *s));
        if let Some(sort) = sort {
            let cell = |i: usize| -> Option<&Snak> {
                if sort == "value" {
                    Some(&st[i].mainsnak)
                } else {
                    columns
                        .iter()
                        .find(|k| k.as_str() == sort)
                        .and_then(|k| Group::cell(st, i, k))
                }
            };
            // A stable sort, so that rows that tie keep the page's order; an empty cell
            // stays last in either direction.
            rows.sort_by(|&a, &b| {
                let (x, y) = (cell(a), cell(b));
                match (x, y) {
                    (Some(_), Some(_)) if ask.desc => cmp_shown(self, y, x),
                    _ => cmp_shown(self, x, y),
                }
            });
        }
        let needle = ask.filter.to_lowercase();
        if !needle.is_empty() {
            rows.retain(|&i| {
                let s = &st[i];
                value_text(&self.snak_model(&s.mainsnak))
                    .to_lowercase()
                    .contains(&needle)
                    || s.qualifiers.iter().any(|(_, snaks)| {
                        snaks.iter().any(|q| {
                            value_text(&self.snak_model(q))
                                .to_lowercase()
                                .contains(&needle)
                        })
                    })
            });
        }
        let total = rows.len();
        // A page past the end is the last page.
        let offset = if total == 0 {
            0
        } else {
            ask.offset.min((total - 1) / ask.limit * ask.limit)
        };
        let end = (offset + ask.limit).min(total);
        let page = &rows[offset..end];

        let ranked = st.iter().any(|s| s.rank != Rank::Normal);
        let label = self.label_of(property);
        let text = |t: String| GridCell {
            header: false,
            align_class: None,
            hidden: false,
            content: CellContent::Text { text: t },
        };
        let mut head = vec![text(self.m.get("ts-full-view-value"))];
        for k in &columns {
            head.push(GridCell {
                header: false,
                align_class: None,
                hidden: false,
                content: CellContent::Link {
                    link: self.property_link_model(k.as_str()),
                },
            });
        }
        if ranked {
            head.push(text(self.m.get("ts-full-view-rank")));
        }
        // The page's references are its endnotes, numbered in the order its rows cite them.
        self.notes.clear();
        let cited = page.iter().any(|&i| !st[i].references.is_empty());
        if cited {
            head.push(text(self.m.get("ts-column-sources")));
        }
        let grid_rows: Vec<GridRow> = page
            .iter()
            .map(|&i| {
                let s = &st[i];
                let mut cells = vec![GridCell {
                    header: true,
                    align_class: None,
                    hidden: false,
                    content: CellContent::Statement {
                        main: self.snak_model(&s.mainsnak),
                        span: true,
                        badge: None,
                        chips: self.statement_chips_model(s),
                        qualifiers: Vec::<Qualifier>::new(),
                        marks: Vec::<Mark>::new(),
                    },
                }];
                for k in &columns {
                    let values: Vec<Value> = s
                        .qualifiers
                        .iter()
                        .filter(|(q, _)| q == k)
                        .flat_map(|(_, snaks)| snaks.iter().map(|v| self.snak_model(v)))
                        .collect();
                    cells.push(GridCell {
                        header: false,
                        align_class: None,
                        hidden: false,
                        content: match values.len() {
                            0 => CellContent::Empty,
                            1 => CellContent::Value {
                                value: values.into_iter().next().expect("one value"),
                            },
                            _ => CellContent::Values { values },
                        },
                    });
                }
                if ranked {
                    cells.push(text(match s.rank {
                        Rank::Preferred => self.m.get("ts-best-value"),
                        Rank::Deprecated => self.m.get("ts-full-view-deprecated"),
                        Rank::Normal => String::new(),
                    }));
                }
                if cited {
                    let mut nums: Vec<usize> = Vec::new();
                    for r in &s.references {
                        let n = self.notes.number(r, property);
                        if !nums.contains(&n) {
                            nums.push(n);
                        }
                    }
                    cells.push(GridCell {
                        header: false,
                        align_class: None,
                        hidden: false,
                        content: CellContent::Marks {
                            marks: nums.into_iter().map(|n| self.mark(n)).collect(),
                        },
                    });
                }
                GridRow {
                    id: s.id.as_ref().map(|i| i.as_str().to_string()),
                    best: s.rank == Rank::Preferred,
                    cells,
                }
            })
            .collect();

        let mut sorts = vec![
            (
                String::new(),
                self.m.get("ts-full-view-sort-shown"),
                sort.is_none(),
            ),
            (
                "value".to_string(),
                self.m.get("ts-full-view-value"),
                sort == Some("value"),
            ),
        ];
        for k in &columns {
            sorts.push((
                k.as_str().to_string(),
                self.label_of(k.as_str()),
                sort == Some(k.as_str()),
            ));
        }
        let limit = if ask.limit == DEFAULT_LIMIT {
            String::new()
        } else {
            ask.limit.to_string()
        };
        let items = vec![
            FormItem::text(self.m.get("ts-full-view-filter"), "filter", &ask.filter),
            FormItem::select(self.m.get("ts-full-view-sort"), "sort", sorts),
            FormItem::select(
                self.m.get("ts-full-view-order"),
                "dir",
                vec![
                    (String::new(), self.m.get("ts-full-view-asc"), !ask.desc),
                    ("desc".into(), self.m.get("ts-full-view-desc"), ask.desc),
                ],
            ),
            FormItem::numeric(self.m.get("ts-full-view-limit"), "limit", &limit),
        ];
        let shown = Ask {
            sort: sort.map(str::to_string),
            ..ask.clone()
        };
        let step = |to: usize, key: &str| Choice {
            href: shown.href(&title, to),
            label: self.m.with(key, &[&ask.limit.to_string()]),
            current: false,
        };
        let previous =
            (offset > 0).then(|| step(offset.saturating_sub(ask.limit), "ts-full-view-previous"));
        let next = (end < total).then(|| step(end, "ts-full-view-next"));
        FullView {
            pid: property.to_string(),
            heading: self.m.with("ts-full-view-heading", &[&label]),
            property: self.property_link_model(property),
            back: Choice {
                href: format!("/wiki/{}#{property}", title_url(&title)),
                label: self.m.get("ts-full-view-back"),
                current: false,
            },
            form: Form {
                label: self.m.get("ts-full-view-form"),
                title,
                property: property.to_string(),
                items,
                apply: self.m.get("ts-full-view-apply"),
            },
            summary: if total == 0 {
                self.m.get(if st.is_empty() {
                    "ts-group-empty"
                } else {
                    "ts-full-view-none"
                })
            } else {
                self.m.with(
                    "ts-full-view-range",
                    &[
                        &(offset + 1).to_string(),
                        &end.to_string(),
                        &total.to_string(),
                    ],
                )
            },
            grid: (total > 0).then_some(Grid {
                caption: label,
                head,
                rows: grid_rows,
            }),
            pager: (previous.is_some() || next.is_some()).then(|| Pager {
                label: self.m.get("ts-full-view-pager"),
                previous,
                next,
            }),
            endnotes: self.endnotes_model(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    // 19 §4.3 (0003 §3): the full view's address names the property, and keeps the
    // sort, the filter and the page.
    #[test]
    fn the_ask_reads_the_query_and_writes_it_back() {
        assert_eq!(Ask::of(&query(&[("tab", "labels")])), None);
        assert_eq!(Ask::of(&query(&[("property", "5")])), None);
        let plain = Ask::of(&query(&[("property", "P50")])).unwrap();
        assert_eq!((plain.offset, plain.limit), (0, DEFAULT_LIMIT));
        assert_eq!(plain.href("Item:Q1", 0), "/wiki/Item:Q1?property=P50");
        let ask = Ask::of(&query(&[
            ("property", "P50"),
            ("sort", "WDP1545"),
            ("dir", "desc"),
            ("filter", " smith "),
            ("limit", "9999"),
            ("offset", "20"),
        ]))
        .unwrap();
        assert_eq!(ask.sort.as_deref(), Some("WDP1545"));
        assert!(ask.desc);
        assert_eq!(ask.filter, "smith");
        assert_eq!(ask.limit, MAX_LIMIT);
        assert_eq!(
            ask.href("Item:Q1", 500),
            "/wiki/Item:Q1?property=P50&sort=WDP1545&dir=desc&filter=smith&limit=500&offset=500"
        );
        // A sort that is neither `value` nor a property is no sort; a limit of 0 is the
        // default.
        let odd = Ask::of(&query(&[
            ("property", "P50"),
            ("sort", "x y"),
            ("limit", "0"),
        ]))
        .unwrap();
        assert_eq!((odd.sort, odd.limit), (None, DEFAULT_LIMIT));
    }
}

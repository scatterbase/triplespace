//! Entity pages against the fake API of `tests/common/fixture_api.rs`: snapshots of each
//! page kind and region, and their caching.
//!
//! Update the snapshots with `INSTA_UPDATE=always cargo test -p triplespace-ui --test entity`
//! and review the diff.

mod common;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use common::fixture_api::FixtureApi;
use http_body_util::BodyExt as _;
use serde_json::Value;
use tower::ServiceExt as _;
use triplespace_client::Client;

async fn get(uri: &str) -> (StatusCode, HeaderMap, String) {
    get_from(FixtureApi::new(), uri).await
}

async fn get_from(api: FixtureApi, uri: &str) -> (StatusCode, HeaderMap, String) {
    let req = Request::get(uri)
        .header(header::HOST, "librarybase.org")
        .body(Body::empty())
        .unwrap();
    let r = common::site_router(Client::new(api))
        .oneshot(req)
        .await
        .unwrap();
    let status = r.status();
    let headers = r.headers().clone();
    let body = r.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8(body.to_vec()).unwrap())
}

/// The page's `<main>`, which is what these snapshots are about; the frame has its own
/// tests.
/// A fragment as its page draws it: `action=render` makes a fragment's links full URLs
/// (0057 §8), and a page keeps its paths.
fn with_paths(fragment: &str) -> String {
    fragment
        .replace("=\"https://librarybase.org/", "=\"/")
        .replace("=\"https://www.wikidata.org/w", "=\"/w")
}

fn main_of(html: &str) -> String {
    let start = html.find("<main").expect("a <main>");
    let end = html.find("</main>").expect("a </main>") + "</main>".len();
    html[start..end].replace("><", ">\n<")
}

#[tokio::test]
async fn a_local_item_reads_without_javascript() {
    let (status, h, html) = get("/wiki/Item:Q6").await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("<title>Six &amp; more (Q6) – librarybase</title>"));
    assert!(
        h[header::CACHE_CONTROL]
            .to_str()
            .unwrap()
            .starts_with("public")
    );
    let tags = h["cache-tag"].to_str().unwrap();
    assert!(tags.contains("entity:Q6"), "{tags}");
    // The page is tagged with its subject and not with the entities it drew labels
    // from (0057 §6): a large item's labels come from thousands.
    assert_eq!(tags, "entity:Q6");
    assert!(h.get(header::ETAG).is_some());
    insta::assert_snapshot!("item_statements", main_of(&html));
}

#[tokio::test]
async fn item_tabs() {
    for (tab, name) in [
        ("identifiers", "item_identifiers"),
        ("labels", "item_labels"),
        ("sitelinks", "item_sitelinks"),
    ] {
        let (status, _, html) = get(&format!("/wiki/Item:Q6?tab={tab}")).await;
        assert_eq!(status, StatusCode::OK, "{tab}");
        insta::assert_snapshot!(name, main_of(&html));
    }
}

#[tokio::test]
async fn a_property_a_domain_and_a_foreign_item() {
    for (uri, name) in [
        ("/wiki/Property:P3", "property"),
        ("/wiki/Domain:wikipedia.org", "domain"),
        // The Identifiers tab of a Domain lists the item the key-mapped provider mapped
        // onto it, by its upstream ID, linked upstream (0002 A44).
        (
            "/wiki/Domain:wikipedia.org?tab=identifiers",
            "domain_identifiers",
        ),
        ("/wiki/Item:WDQ65", "foreign_item"),
        ("/wiki/Item:WDQ65?tab=sitelinks", "foreign_item_sitelinks"),
    ] {
        let (status, _, html) = get(uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        insta::assert_snapshot!(name, main_of(&html));
    }
    let (_, _, prop) = get("/wiki/Property:P3").await;
    assert!(
        !prop.contains("tab=sitelinks"),
        "a property has no Sitelinks tab"
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn regions_are_the_pages_own_parts() {
    let (_, _, page) = get("/wiki/Item:Q6").await;
    let (_, _, identifiers_tab) = get("/wiki/Item:Q6?tab=identifiers").await;
    for (region, name) in [
        ("statements/P2", "region_statements_p2"),
        ("statements/P99", "region_statements_empty"),
        ("terms", "region_terms"),
        ("identifiers", "region_identifiers"),
    ] {
        let (status, h, html) = get(&format!(
            "/w/index.php?title=Item:Q6&action=render&region={region}"
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{region}");
        assert!(!html.contains("<html"), "{region} has no frame");
        assert!(
            h[header::CACHE_CONTROL]
                .to_str()
                .unwrap()
                .starts_with("public")
        );
        let holder = if region == "identifiers" {
            &identifiers_tab
        } else {
            &page
        };
        if region != "statements/P99" {
            assert!(
                holder.contains(&with_paths(&html)),
                "{region} is drawn on its page as served alone"
            );
            assert!(
                !html.contains("href=\"/wiki/"),
                "{region}'s links are full URLs"
            );
        }
        insta::assert_snapshot!(name, html.replace("><", ">\n<"));
    }
    // The other rows of the table (0057 §8): `sitelinks` is that tab's content, and with
    // no region at all the fragment is the Statements tab without the frame.
    let (_, page_h, _) = get("/wiki/Item:Q6").await;
    let (_, _, sitelinks_tab) = get("/wiki/Item:Q6?tab=sitelinks").await;
    for (uri, holder) in [
        (
            "/wiki/Item:Q6?action=render&region=sitelinks",
            &sitelinks_tab,
        ),
        ("/wiki/Item:Q6?action=render", &page),
        ("/wiki/Item:Q6?action=render&region=statements", &page),
    ] {
        let (status, h, html) = get(uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert!(!html.contains("<html") && !html.is_empty(), "{uri}");
        assert!(
            holder.contains(&with_paths(&html)),
            "{uri} is its page's part"
        );
        // A region is cached and purged as its page: the same tags and the same `ETag`.
        assert!(h.get("cache-tag").is_some() && h.get(header::ETAG).is_some());
        assert_eq!(h.get(header::ETAG), page_h.get(header::ETAG), "{uri}");
        assert_eq!(h.get("cache-tag"), page_h.get("cache-tag"), "{uri}");
    }
    let (status, _, _) = get("/wiki/Item:Q6?action=render&region=nonsense").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let req = Request::get("/wiki/Item:Q6?action=render&region=terms")
        .header(header::HOST, "librarybase.org")
        .header("x-triplespace-ui-build", "an-older-build")
        .body(Body::empty())
        .unwrap();
    let r = common::site_router(Client::new(FixtureApi::new()))
        .oneshot(req)
        .await
        .unwrap();
    assert_eq!(
        r.status(),
        StatusCode::CONFLICT,
        "build skew reloads instead of swapping"
    );
    // 0057 §8; 0097 §15: the build names the skin that drew the page and its version,
    // so the binary's build alone is another build, and so is another skin's.
    let site = triplespace_ui::Site::new(Client::new(FixtureApi::new()));
    let skin = site
        .skins()
        .choose(None, None, None, None)
        .expect("a default skin")
        .build();
    let binary = triplespace_ui::assets::build_id();
    for (build, status) in [
        (format!("{binary}+{skin}"), StatusCode::OK),
        (binary.to_string(), StatusCode::CONFLICT),
        (format!("{binary}+{skin}9"), StatusCode::CONFLICT),
        (format!("{binary}+plain 0.0.0"), StatusCode::CONFLICT),
    ] {
        let req = Request::get("/wiki/Item:Q6?action=render&region=terms")
            .header(header::HOST, "librarybase.org")
            .header("x-triplespace-ui-build", &build)
            .body(Body::empty())
            .unwrap();
        let r = common::site_router(Client::new(FixtureApi::new()))
            .oneshot(req)
            .await
            .unwrap();
        assert_eq!(r.status(), status, "{build}");
    }
    // Drawn with another skin, the same request is that skin's build.
    let req = Request::get("/wiki/Item:Q6?action=render&region=terms&useskin=plain")
        .header(header::HOST, "librarybase.org")
        .header("x-triplespace-ui-build", format!("{binary}+{skin}"))
        .body(Body::empty())
        .unwrap();
    let r = common::site_router(Client::new(FixtureApi::new()))
        .oneshot(req)
        .await
        .unwrap();
    assert_eq!(
        r.status(),
        StatusCode::CONFLICT,
        "a change of skin is build skew"
    );
}

#[tokio::test]
async fn missing_and_invalid_entities_are_404() {
    for uri in ["/wiki/Item:Q404", "/wiki/Item:bogus"] {
        let (status, _, html) = get(uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        assert!(html.contains("There is no entity at"), "{uri}");
    }
}

#[tokio::test]
async fn uselang_sets_language_direction_and_labels() {
    let (_, _, html) = get("/wiki/Item:Q6?uselang=ar").await;
    assert!(
        html.contains(
            "<html class=\"client-nojs skin-theme-clientpref-os\" lang=\"ar\" dir=\"rtl\">"
        )
    );
    assert!(html.contains(">ستة</h1>"), "the Arabic label");
    let (_, _, de) = get("/wiki/Item:Q6?uselang=de").await;
    assert!(de.contains(">Sechs</h1>"));
    assert!(
        de.contains(">Zahl</a>"),
        "linked labels follow the reader's language too"
    );
    let (_, _, fallback) = get("/wiki/Item:WDQ65?uselang=de").await;
    assert!(
        fallback.contains("lang=\"en\" dir=\"auto\">Los Angeles</h1>"),
        "an English fallback is marked"
    );
}

/// One group of a mirrored Wikidata item, as `action=render` serves it.
async fn wd_group(q: &str, p: &str) -> String {
    let (status, _, html) = get_from(
        FixtureApi::wikidata(),
        &format!("/w/index.php?title=Item:WD{q}&action=render&region=statements/WD{p}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{q} {p}");
    html
}

// 0034 §3: the group is drawn on the server, its chart as SVG.
#[tokio::test]
async fn los_angeles_population_is_a_series_with_a_chart_and_a_table() {
    let html = wd_group("Q65", "P1082").await;
    assert!(html.contains("data-shape=\"series\""));
    assert!(html.contains("<svg class=\"ts-chart\""), "the chart");
    assert!(html.contains("ts-views__panel--b"), "a table to switch to");
    assert!(
        html.contains("<span class=\"ts-subtle\">in "),
        "when the headline was measured"
    );
    insta::assert_snapshot!("shape_series", html.replace("><", ">\n<"));
}

#[tokio::test]
async fn los_angeles_mayors_are_a_timeline() {
    let html = wd_group("Q65", "P6").await;
    assert!(html.contains("data-shape=\"timeline\""));
    assert!(html.contains("<svg class=\"ts-axis\""));
    assert!(html.contains("class=\"ts-period\">since ") || html.contains("class=\"ts-period\">"));
    assert!(html.contains("Best value"), "the best value leads");
    insta::assert_snapshot!("shape_timeline", html.replace("><", ">\n<"));
}

#[tokio::test]
async fn pluto_folds_its_other_classes_and_the_deprecated_planet() {
    let html = wd_group("Q339", "P31").await;
    assert!(html.contains(">5 other values</summary>"), "{html}");
    assert!(html.contains(">1 deprecated</summary>"));
    assert!(html.contains("ts-statement--deprecated"));
    assert!(
        html.contains("title=\"Queries and infoboxes return only this value\""),
        "the badge's tooltip"
    );
    let best = html.find("ts-chip--best").unwrap();
    assert!(
        best < html.find("other values").unwrap(),
        "the best value leads"
    );
    insta::assert_snapshot!("shape_best_and_deprecated", html.replace("><", ">\n<"));
}

#[tokio::test]
async fn manganese_ionic_radii_are_a_table_with_a_matrix() {
    let html = wd_group("Q731", "P10685").await;
    assert!(html.contains("data-shape=\"table\""));
    assert!(html.contains(">Matrix</label>"));
    assert!(html.contains("<table class=\"cdx-table__table\">"));
    assert!(
        html.contains("<span class=\"ts-visually-hidden\">"),
        "repeated cells are hidden but kept"
    );
    insta::assert_snapshot!("shape_table_matrix", html.replace("><", ">\n<"));
}

#[tokio::test]
async fn large_groups_show_ten_values_then_the_rest() {
    let html = wd_group("Q731", "P2877").await;
    assert!(html.contains("data-shape=\"chips\""));
    assert!(html.contains(">Show 87 more values</summary>"));
    let names = wd_group("Q1520", "P1448").await;
    assert!(names.contains("data-shape=\"timeline\""));
    assert!(names.contains(">Show 18 more values</summary>"));
}

/// 19 §4.3 (0003 §3, A23): "Open full view" follows a large group's first values, and the
/// full view is the group's property on the entity's own address, every value a row,
/// paged, sorted and filtered as the address asks.
#[tokio::test]
async fn a_large_group_links_to_its_full_view() {
    let html = wd_group("Q1520", "P1448").await;
    assert!(
        with_paths(&html)
            .contains("<a href=\"/wiki/Item:WDQ1520?property=WDP1448\">Open full view</a>"),
        "{html}"
    );
    // A group that is not large has no such link.
    let small = wd_group("Q900001", "P2093").await;
    assert!(!small.contains("Open full view"));
    let get = |uri: &'static str| get_from(FixtureApi::wikidata(), uri);

    let (status, _, page) = get("/wiki/Item:WDQ1520?property=WDP1448&limit=10").await;
    assert_eq!(status, StatusCode::OK);
    let main = main_of(&page);
    assert!(main.contains("Values 1 to 10 of 28"), "{main}");
    assert_eq!(main.matches("<th scope=\"row\"").count(), 10);
    assert!(
        main.contains("offset=10\" rel=\"next\">Next 10</a>"),
        "{main}"
    );
    assert!(!main.contains("rel=\"prev\""));
    assert!(main.contains("Back to all statements"));
    // The form keeps the entity and the property, and works by GET.
    assert!(main.contains("<input type=\"hidden\" name=\"property\" value=\"WDP1448\">"));
    // No editing here.
    assert!(!page.contains("ts-edit-data"));

    // The last page, and a page past the end, which is the last page.
    for offset in ["20", "5000"] {
        let (_, _, last) = get_from(
            FixtureApi::wikidata(),
            &format!("/wiki/Item:WDQ1520?property=WDP1448&limit=10&offset={offset}"),
        )
        .await;
        let last = main_of(&last);
        assert!(last.contains("Values 21 to 28 of 28"), "{last}");
        assert!(last.contains("rel=\"prev\">Previous 10</a>"));
        assert!(!last.contains("rel=\"next\""));
    }

    // Sorting by a qualifier column, each way: the rows change places and none is lost.
    let rows = |html: &str| -> Vec<String> {
        main_of(html)
            .split("<tr id=\"")
            .skip(1)
            .map(|r| r.split('"').next().unwrap().to_string())
            .collect()
    };
    let (_, _, shown) = get("/wiki/Item:WDQ1520?property=WDP1448").await;
    let (_, _, up) = get("/wiki/Item:WDQ1520?property=WDP1448&sort=WDP580").await;
    let (_, _, down) = get("/wiki/Item:WDQ1520?property=WDP1448&sort=WDP580&dir=desc").await;
    let (shown, up, down) = (rows(&shown), rows(&up), rows(&down));
    assert_eq!(shown.len(), 28);
    assert_eq!(up.len(), 28);
    assert_ne!(up, down);
    assert_ne!(up, shown, "the page's order is newest first");
    let mut sorted = up.clone();
    sorted.sort();
    let mut all = shown.clone();
    all.sort();
    assert_eq!(sorted, all, "sorting loses no row");

    // Filtering keeps the rows that contain the text, and says when none does.
    let (_, _, none) = get("/wiki/Item:WDQ1520?property=WDP1448&filter=zzzznothing").await;
    let none = main_of(&none);
    assert!(none.contains("No value matches."), "{none}");
    assert!(!none.contains("<table"));

    // A property the entity has no statements for reads as an empty group.
    let (status, _, empty) = get("/wiki/Item:WDQ1520?property=WDP99999999").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!main_of(&empty).contains("<table"));
}

#[tokio::test]
async fn authors_by_ordinal_are_a_numbered_list_and_deprecated_only_is_no_current_value() {
    let html = wd_group("Q900001", "P2093").await;
    assert!(html.contains("<ol class=\"ts-numbered\">"));
    let order: Vec<usize> = [
        "value=\"1\"",
        "value=\"2\"",
        "value=\"3\"",
        "value=\"10\"",
        "value=\"12\"",
    ]
    .iter()
    .map(|v| html.find(v).unwrap_or_else(|| panic!("{v} in {html}")))
    .collect();
    assert!(
        order.windows(2).all(|w| w[0] < w[1]),
        "10 after 3, not after 1"
    );
    let none = wd_group("Q900001", "P31").await;
    assert!(none.contains(">No current value</p>"));
    assert!(none.contains("<details class=\"ts-fold ts-fold--deprecated\" open>"));
    assert!(
        none.contains("ts-deprecated__reason"),
        "labeled with its reason"
    );
}

#[tokio::test]
async fn every_mirrored_group_renders_on_its_page() {
    let (status, _, html) = get_from(FixtureApi::wikidata(), "/wiki/Item:WDQ731").await;
    assert_eq!(status, StatusCode::OK);
    let region = wd_group("Q731", "P10685").await;
    assert!(
        html.contains(&with_paths(&region)),
        "the region is drawn on its page as served alone"
    );
}

/// Serves the fixture site, the mirrored Wikidata snapshots included, for screenshots
/// and axe: `TS_PREVIEW=127.0.0.1:8099 cargo test -p triplespace-ui --test entity
/// preview -- --ignored`, then open `/wiki/Item:WDQ65`.
#[tokio::test]
#[ignore = "serves until stopped"]
async fn preview() {
    let addr = std::env::var("TS_PREVIEW").unwrap_or_else(|_| "127.0.0.1:8099".into());
    let listener = tokio::net::TcpListener::bind(&addr).await.unwrap();
    axum::serve(
        listener,
        common::site_router(Client::new(FixtureApi::wikidata())),
    )
    .await
    .unwrap();
}

/// The redirect a request answers with, if any.
async fn location(uri: &str) -> (StatusCode, Option<String>) {
    let (status, h, _) = get(uri).await;
    (
        status,
        h.get(header::LOCATION)
            .map(|v| v.to_str().unwrap().to_string()),
    )
}

#[tokio::test]
async fn the_header_box_goes_straight_to_an_entity() {
    for (text, to) in [
        ("Q6", "/wiki/Item:Q6"),
        ("q6", "/wiki/Item:Q6"),
        ("P3", "/wiki/Property:P3"),
        ("Item:Q6", "/wiki/Item:Q6"),
        ("WDQ65", "/wiki/Item:WDQ65"),
        ("wikipedia.org", "/wiki/Domain:wikipedia.org"),
        ("Domain:Wikipedia.org", "/wiki/Domain:wikipedia.org"),
    ] {
        let (status, loc) = location(&format!(
            "/w/index.php?title=Special:Search&search={}",
            text.replace(':', "%3A")
        ))
        .await;
        assert_eq!(status, StatusCode::FOUND, "{text}");
        assert_eq!(loc.as_deref(), Some(to), "{text}");
    }
}

#[tokio::test]
async fn search_results_are_grouped_by_kind() {
    let (status, h, html) = get("/w/index.php?title=Special:Search&search=six&fulltext=1").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        h[header::CACHE_CONTROL]
            .to_str()
            .unwrap()
            .starts_with("public")
    );
    assert!(html.contains("<title>Search – librarybase</title>"));
    assert!(html.contains("href=\"/wiki/Item:Q6\" class=\"ts-hit__title\""));
    assert!(html.contains(">Items</h2>"));
    assert!(
        !html.contains(">Properties</h2>"),
        "a kind with no results is left out"
    );
    assert!(html.contains("value=\"six\""), "the boxes keep the text");
    insta::assert_snapshot!("search_six", main_of(&html));

    let (_, _, alias) = get("/w/index.php?title=Special:Search&search=half&fulltext=1").await;
    assert!(alias.contains("Also known as <bdi><span>half dozen</span></bdi>"));

    let (_, _, props) = get("/w/index.php?title=Special:Search&search=in&fulltext=1&ns122=1").await;
    assert!(props.contains(">Properties</h2>"));
    assert!(props.contains(">instance of<"));
    assert!(!props.contains(">Items</h2>"));
    assert!(props.contains("aria-current=\"page\">Properties</a>"));
}

#[tokio::test]
async fn an_id_is_offered_or_reported_missing() {
    let (_, _, html) = get("/w/index.php?title=Special:Search&search=Q6&fulltext=1").await;
    assert!(html.contains(">Go to Item:Q6</a>"));
    let (status, _, missing) = get("/w/index.php?title=Special:Search&search=Q404").await;
    assert_eq!(status, StatusCode::OK);
    assert!(missing.contains("There is no entity at Item:Q404."));
    let (status, _, word) = get("/w/index.php?title=Special:Search&search=Paris").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a word is searched, not taken for an ID"
    );
    assert!(!word.contains("There is no entity"));
    assert!(word.contains("No items, properties, domains or pages match “Paris”."));
    let (_, _, empty) = get("/wiki/Special:Search").await;
    assert!(empty.contains("class=\"ts-search-intro\""));
}

/// Document pages are found by their titles (0010 §3; 19 §2.1): the exact title of one
/// goes straight to it from the header's box, however it is cased, and a prefix lists
/// pages as a group of their own, which `ns0=1` asks for alone.
#[tokio::test]
async fn pages_are_found_by_title() {
    for (text, to) in [
        ("Librarybase:About", "/wiki/Librarybase:About"),
        ("librarybase:about", "/wiki/Librarybase:About"),
        ("Project:About", "/wiki/Librarybase:About"),
        ("printing", "/wiki/Printing"),
    ] {
        let (status, loc) = location(&format!(
            "/w/index.php?title=Special:Search&search={}",
            text.replace(':', "%3A")
        ))
        .await;
        assert_eq!(status, StatusCode::FOUND, "{text}");
        assert_eq!(loc.as_deref(), Some(to), "{text}");
    }
    let (_, _, html) = get("/w/index.php?title=Special:Search&search=Printing&fulltext=1").await;
    assert!(html.contains(">Go to Printing</a>"), "{html}");
    assert!(html.contains(">Pages</h2>"));
    assert!(html.contains("href=\"/wiki/Printing\" class=\"ts-hit__title\""));
    assert!(html.contains("href=\"/wiki/Librarybase:Printing_presses\" class=\"ts-hit__title\""));
    assert!(!html.contains(">Items</h2>"), "no item starts with it");

    let (_, _, only) = get("/w/index.php?title=Special:Search&search=p&fulltext=1&ns0=1").await;
    assert!(only.contains(">Pages</h2>") && !only.contains(">Properties</h2>"));
    assert!(only.contains("aria-current=\"page\">Pages</a>"));
    assert!(only.contains("name=\"ns0\""), "the form keeps the kind");
}

#[tokio::test]
async fn search_pages_through_one_kind() {
    let (_, _, first) =
        get("/w/index.php?title=Special:Search&search=&fulltext=1&ns122=1&limit=5").await;
    assert!(
        first.contains("class=\"ts-search-intro\""),
        "no text, no search"
    );
    let (_, _, page1) =
        get("/w/index.php?title=Special:Search&search=p&fulltext=1&ns122=1&limit=1").await;
    assert!(page1.contains("rel=\"next\""), "{page1}");
    assert!(!page1.contains("rel=\"prev\""));
    let (_, _, page2) =
        get("/w/index.php?title=Special:Search&search=p&fulltext=1&ns122=1&limit=1&offset=1").await;
    assert!(page2.contains("rel=\"prev\""));
}

async fn get_signed_in(uri: &str) -> (StatusCode, HeaderMap, String) {
    let req = Request::get(uri)
        .header(header::HOST, "librarybase.org")
        .header(header::COOKIE, "triplespace_session=alice")
        .body(Body::empty())
        .unwrap();
    let r = common::site_router(Client::new(FixtureApi::new()))
        .oneshot(req)
        .await
        .unwrap();
    let status = r.status();
    let headers = r.headers().clone();
    let body = r.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn a_signed_in_viewer_gets_the_edit_buttons_and_data() {
    let (status, h, html) = get_signed_in("/wiki/Item:Q6").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(h[header::CACHE_CONTROL], "private, no-cache");
    assert!(html.contains("data-ts-edit=\"terms\""));
    assert!(
        html.contains(
            " title=\"Edit the label, description and aliases\" hidden><svg class=\"ts-edit__icon\""
        ),
        "hidden until the script shows it"
    );
    let start = html
        .find("<script type=\"application/json\" id=\"ts-edit-data\">")
        .expect("the data block");
    let rest = &html[start..];
    let end = rest.find("</script>").unwrap();
    let json_text = &rest[rest.find('>').unwrap() + 1..end];
    let data: Value = serde_json::from_str(&json_text.replace("<\\/", "</")).unwrap();
    assert_eq!(data["id"], "Q6");
    assert_eq!(data["title"], "Item:Q6");
    assert_eq!(data["messages"]["ts-edit-save"], "Save");
    let (_, _, region) = {
        let req = "/w/index.php?title=Item:Q6&action=render&region=terms";
        get_signed_in(req).await
    };
    assert!(
        region.contains("data-ts-edit=\"terms\""),
        "the region keeps its button"
    );
    assert!(html.contains(
        "data-ts-edit=\"group\" data-property=\"P3\" aria-label=\"Edit the values of population\""
    ));
    assert!(html.contains("data-ts-edit=\"add-statement\""));
    assert_eq!(data["conceptBase"], "https://librarybase.org/entity/");
    let (_, _, group) =
        get_signed_in("/w/index.php?title=Item:Q6&action=render&region=statements/P3").await;
    assert!(
        group.contains("data-ts-edit=\"group\""),
        "a group's region keeps its button"
    );

    // A mirrored entity is edited too (19 §4.7; 0003 §8 A25): the editor is told what each
    // mirror graph is called, to say where a value comes from.
    let (_, _, foreign) = get_signed_in("/wiki/Item:WDQ65").await;
    let at = foreign
        .find("<script type=\"application/json\" id=\"ts-edit-data\">")
        .expect("a mirrored entity's edit data");
    let block = &foreign[at..];
    let json = &block[block.find('>').unwrap() + 1..block.find("</script>").unwrap()];
    let data: serde_json::Value = serde_json::from_str(json).unwrap();
    assert_eq!(data["id"], "WDQ65");
    assert_eq!(data["sources"]["mirror/wikidata"], "Wikidata", "{data}");
    assert!(foreign.contains("data-ts-edit=\"group\""));
    let (_, _, anon) = get("/wiki/Item:Q6").await;
    assert!(
        !anon.contains("ts-edit"),
        "an anonymous reader, whose page is public, edits nothing"
    );
}

#[tokio::test]
async fn the_history_tab_lists_the_entitys_rows() {
    // A local item: one source, so no switch; the adoption and the bot's edit.
    let (status, h, html) = get("/wiki/Item:Q6?action=history").await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("<title>Six &amp; more (Q6) – librarybase</title>"));
    assert!(h["cache-tag"].to_str().unwrap().contains("entity:Q6"));
    let main = main_of(&html);
    assert!(main.contains("aria-current=\"page\">History</a>"), "{main}");
    assert!(main.contains("ts-change--edit"));
    assert!(
        !main.contains("ts-history__switch"),
        "one source: no switch"
    );
    assert!(!main.contains("ts-history__note"));
    assert!(main.contains(">adopt<"), "the adoption's row");
    assert!(main.contains("href=\"/wiki/Special:Contributions/Alice_bot\""));
    insta::assert_snapshot!("history_item", main);

    // A mirrored domain: the provider's sync with its chip, the latest-only note; the
    // switch needs two sources, which this fixture's provenance does not have.
    let (status, _, html) = get("/wiki/Domain:wikipedia.org?action=history").await;
    assert_eq!(status, StatusCode::OK);
    let main = main_of(&html);
    assert!(main.contains("ts-change--sync"), "{main}");
    assert!(main.contains("ts-chip--p-xd"), "the provider's chip");
    assert!(
        main.contains("Only the latest state from Internet Domains Wikibase is kept here"),
        "{main}"
    );
    insta::assert_snapshot!("history_domain", main);

    // The source switch narrows the feed; the fake API honours `source`.
    let (_, _, html) = get("/wiki/Domain:wikipedia.org?action=history&source=local").await;
    assert!(main_of(&html).contains("No history is held for this entity."));

    // An unknown entity's history is the entity's own 404.
    let (status, _, _) = get("/wiki/Item:Q404?action=history").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_diff_page_draws_a_change_as_statements() {
    // `diff={revid}` resolves the revision to its record, then draws the change.
    let (status, h, html) = get("/wiki/Item:Q6?diff=907").await;
    assert_eq!(status, StatusCode::OK, "{html}");
    assert!(h["cache-tag"].to_str().unwrap().contains("entity:Q6"));
    let main = main_of(&html);
    assert!(main.contains("aria-current=\"page\">History</a>"));
    assert!(main.contains("Revision 907"));
    assert!(main.contains("rank and a value"));
    // Two columns, as Wikibase draws a diff (0010 §6): each term headed by what it is on
    // both sides, what came marked + on the right.
    assert!(main.contains("<table class=\"ts-wbdiff\">"), "{main}");
    assert!(
        main.contains("Labels / <span class=\"ts-wbdiff__key\">fr</span>"),
        "{main}"
    );
    assert!(
        main.contains(
            "<td class=\"ts-diff__cell ts-diff__cell--added\">\n<ins class=\"ts-wbdiff__change\" lang=\"fr\" dir=\"auto\">Six</ins>"
        ),
        "{main}"
    );
    assert!(main.contains("Property / "), "{main}");
    assert!(main.contains("eine gerade Zahl"));
    assert!(main.contains("6 | half dozen | VI"));
    assert!(main.contains(">enwiki<"));
    // Statements: the changed rank shows both sides, the unchanged one is context, the
    // added one has a label from the lookup.
    assert!(main.contains("ts-diff__row--changed"));
    assert!(main.contains("ts-diff__row--unchanged"));
    assert!(main.contains("ts-diff__row--added"));
    assert!(main.contains("Preferred rank"), "the rank after: {main}");
    assert!(
        main.contains("href=\"/wiki/Item:Q2\""),
        "the value's entity is linked: {main}"
    );
    // "About this edit" and the links around the change.
    assert!(main.contains("About this edit"));
    assert!(main.contains("4098:9"));
    assert!(main.contains("href=\"/wiki/Item:Q6?diff=906\""));
    assert!(main.contains("href=\"/wiki/Item:Q6?oldid=906&amp;diff=907\""));
    insta::assert_snapshot!("diff_change", main);

    // The change-set view shows the operation as stored.
    let (_, _, html) = get("/wiki/Item:Q6?diff=907&view=changeset").await;
    let main = main_of(&html);
    assert!(main.contains("ts-diff__changeset"));
    assert!(main.contains("&quot;op&quot;: &quot;add&quot;"), "{main}");

    // A comparison between two revisions.
    let (status, _, html) = get("/wiki/Item:Q6?oldid=900&diff=907").await;
    assert_eq!(status, StatusCode::OK);
    let main = main_of(&html);
    assert!(main.contains("Revision 900") && main.contains("Revision 907"));
    assert!(main.contains("ts-diff__row--changed"));
    assert!(
        !main.contains("About this edit"),
        "a comparison is not one edit"
    );

    // A sync: the upstream versions and the stored summary, no statement diff.
    let (status, _, html) = get("/wiki/Domain:wikipedia.org?diff=8194:41").await;
    assert_eq!(status, StatusCode::OK, "{html}");
    let main = main_of(&html);
    assert!(
        main.contains("Synced from upstream revision 56 to 57."),
        "{main}"
    );
    assert!(main.contains("What the sync changed"));
    assert!(main.contains("href=\"/wiki/Property:P12\""));
    insta::assert_snapshot!("diff_sync", main);

    // Unknown revisions.
    let (status, _, html) = get("/wiki/Item:Q6?diff=1").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(html.contains("There is no such revision of this entity."));
    let (status, _, _) = get("/wiki/Item:Q6?oldid=1&diff=907").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_old_revision_is_the_page_as_it_then_was() {
    let (status, _, html) = get("/wiki/Item:Q6?oldid=907").await;
    assert_eq!(status, StatusCode::OK, "{html}");
    let main = main_of(&html);
    assert!(
        main.contains(
            "This is revision 907 of this entity, as Alice bot saved it on 2026-10-02 14:05:11."
        ),
        "{main}"
    );
    assert!(main.contains("href=\"/wiki/Item:Q6\">Current version</a>"));
    assert!(
        main.contains("data-region=\"statements\"") || main.contains("ts-group"),
        "the statements tab: {main}"
    );
    let (status, _, html) = get("/wiki/Item:Q6?oldid=1").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(html.contains("Revision 1 is not a local revision of this entity."));
}

/// A transport that counts the calls made through it, by path.
#[derive(Clone)]
struct Counted {
    api: FixtureApi,
    calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// Whether the API serves notifications and watching, as a whole instance does: the
    /// bell and the watch star are then part of the page.
    whole: bool,
}

impl triplespace_client::Transport for Counted {
    fn send(
        &self,
        request: triplespace_client::ApiRequest,
    ) -> triplespace_client::transport::BoxFuture<
        '_,
        Result<triplespace_client::ApiResponse, triplespace_client::ClientError>,
    > {
        self.calls
            .lock()
            .unwrap()
            .push(request.path_and_query.clone());
        let q = request.path_and_query.clone();
        let whole = self.whole;
        Box::pin(async move {
            let mut r = self.api.send(request).await?;
            if !whole {
                return Ok(r);
            }
            let mut v: Value = serde_json::from_slice(&r.body).unwrap();
            if q.contains("meta=siteinfo") {
                let caps = v["query"]["triplespace"]["capabilities"]
                    .as_array_mut()
                    .unwrap();
                caps.push("notifications".into());
                caps.push("watchlist".into());
            } else if q.contains("meta=userinfo|notifications|tokens") {
                // The parts of the one session call the fixture API does not answer.
                v["query"]["notifications"] = serde_json::json!({
                    "alert": {"rawcount": 2}, "message": {"rawcount": 0}
                });
                v["query"]["tokens"] =
                    serde_json::json!({"watchtoken": "w+\\", "csrftoken": "c+\\"});
                v["query"]["pages"] = serde_json::json!([{"title": "Item:Q6999", "watched": true}]);
            }
            r.body = serde_json::to_vec(&v).unwrap();
            Ok(r)
        })
    }

    fn embedded(&self) -> bool {
        false
    }
}

/// An item with a statement to each of `n` other items, every one of them an entity the
/// fixture API holds with a label.
fn item_linking_to(n: usize) -> FixtureApi {
    let mut api = FixtureApi::new();
    let mut claims = Vec::new();
    for i in 0..n {
        let id = format!("Q{}", 7000 + i);
        api = api.with(
            &id,
            serde_json::json!({"type": "item", "id": id,
                "labels": {"en": {"language": "en", "value": format!("Linked {i}")}}}),
        );
        claims.push(serde_json::json!({
            "id": format!("Q6999${i:08}-0000-0000-0000-000000000000"),
            "type": "statement", "rank": "normal",
            "mainsnak": {"snaktype": "value", "property": "P2", "datatype": "wikibase-item",
                "datavalue": {"type": "wikibase-entityid",
                    "value": {"entity-type": "item", "id": id}}}
        }));
    }
    api.with(
        "Q6999",
        serde_json::json!({"type": "item", "id": "Q6999",
            "labels": {"en": {"language": "en", "value": "Hub"}},
            "claims": {"P2": claims}}),
    )
}

// 0034 §1 rule 5 (19 §5.1): an entity page reaches its first byte within four API calls,
// however many entities it links to; 0012 §5 (A70): the bundle and the bulk labels.
#[tokio::test]
async fn an_entity_page_with_hundreds_of_links_takes_at_most_four_api_calls() {
    // A reader's page is three calls: `siteinfo`, the bundle and the labels. A signed-in
    // viewer's adds one: who they are, their inbox count and the watch star's facts.
    // On a whole instance the page also draws the bell and the watch star, from that
    // same call.
    for (cookie, whole, most) in [
        (None, false, 3),
        (Some("triplespace_session=alice"), false, 4),
        (Some("triplespace_session=alice"), true, 4),
    ] {
        let counted = Counted {
            api: item_linking_to(700),
            calls: std::sync::Arc::default(),
            whole,
        };
        let mut req = Request::get("/wiki/Item:Q6999").header(header::HOST, "librarybase.org");
        if let Some(c) = cookie {
            req = req.header(header::COOKIE, c);
        }
        let r = common::site_router(Client::new(counted.clone()))
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let body = r.into_body().collect().await.unwrap().to_bytes();
        let html = String::from_utf8(body.to_vec()).unwrap();
        // Every linked entity is named by its label: the first and the last.
        assert!(html.contains(">Linked 0</a>"), "the first link's label");
        assert!(html.contains(">Linked 699</a>"), "the last link's label");
        if whole {
            assert!(
                html.contains(r#"<div class="ts-watch mw-watchlink" id="ca-unwatch">"#),
                "the watch star"
            );
            assert!(
                html.contains("ts-watch--on"),
                "the star says the page is watched"
            );
            assert!(
                html.contains(r#"name="wpEditToken" value="w+\""#),
                "the star's token"
            );
            assert!(html.contains("ts-bell"), "the bell");
        }
        let calls = counted.calls.lock().unwrap().clone();
        let count = |part: &str| calls.iter().filter(|c| c.contains(part)).count();
        assert_eq!(count("/entity/Item:Q6999/page"), 1, "{calls:#?}");
        assert_eq!(
            count("/v0/labels?"),
            1,
            "one call for 701 labels: {calls:#?}"
        );
        assert_eq!(count("action=wbgetentities"), 0, "{calls:#?}");
        assert_eq!(count("/provenance"), 0, "{calls:#?}");
        // The session facts are one call, and the star asks nothing of its own.
        assert_eq!(count("meta=notifications"), 0, "{calls:#?}");
        assert_eq!(count("meta=tokens"), 0, "{calls:#?}");
        assert_eq!(
            count("prop=info"),
            usize::from(cookie.is_some()),
            "{calls:#?}"
        );
        assert_eq!(
            count("meta=userinfo|notifications|tokens"),
            usize::from(cookie.is_some()),
            "{calls:#?}"
        );
        assert!(
            calls.len() <= most,
            "{} API calls for {cookie:?}, the budget is {most}: {:#?}",
            calls.len(),
            calls
                .iter()
                .map(|c| &c[..c.len().min(90)])
                .collect::<Vec<_>>()
        );
    }
}

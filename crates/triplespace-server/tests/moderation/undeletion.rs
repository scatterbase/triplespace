//! What an undeletion leaves as it was, and who may undelete (09 §4.3, §5.3; 0023 A31).

use super::battery::ok;
use super::erasure::{drain, rebuilds_alike};
use super::moves::{moderated, save};
use super::put_back::{ask_revert, reverted, run_job};
use super::*;

/// 09 §4.3 (0023 A31): the revisions a partial undeletion keeps back are hidden for the
/// deletion group, and one that was suppressed stays suppressed: its text for the
/// suppression group alone, before and after a rebuild, and the parts the suppression had
/// left are hidden with it. A revision that is hidden whole is left as it is, so that an
/// administrator who may not suppress can still restore the others.
#[tokio::test(flavor = "multi_thread")]
async fn a_partial_undeletion_leaves_a_suppression() {
    const TEXT: &str = "Zzsuppressed";
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, _anon) = moderated("keptsuppressed").await;
    let t = enc(&token);
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    grant(&app, "Bob", "sysop").await;
    let bt = enc(&bob.csrf().await);
    // What a reader is given of the first revision of a page: the text, and whether it is
    // said to be hidden and suppressed.
    let given = async |c: &mut Client, revid: u64| {
        let r = c
            .api(&format!(
                "action=query&prop=revisions&revids={revid}&rvslots=main\
                 &rvprop=ids%7Cuser%7Ccomment%7Ccontent"
            ))
            .await;
        let row = r["query"]["pages"][0]["revisions"][0].clone();
        (
            r.to_string().contains(TEXT),
            row["texthidden"] == true,
            row["userhidden"] == true,
            row["suppressed"] == true,
        )
    };
    for (title, hide) in [
        ("Project:Half", "content"),
        ("Project:Whole", "content%7Ccomment%7Cuser"),
    ] {
        let held = save(&mut alice, &token, title, TEXT).await;
        let kept = save(&mut alice, &token, title, "Second.").await;
        let back = save(&mut alice, &token, title, "Third.").await;
        let r = alice
            .api_post(&format!(
                "action=revisiondelete&type=revision&ids={held}&hide={hide}&suppress=yes&token={t}"
            ))
            .await;
        assert_eq!(r["revisiondelete"]["items"][0]["status"], "Success", "{r}");
        let r = alice
            .api_post(&format!("action=delete&title={title}&token={t}"))
            .await;
        ok(&r);
        // One who may not suppress adds nothing to a suppression.
        let restore = format!("action=undelete&title={title}&revisions={back}&token=");
        let r = bob.api_post(&format!("{restore}{bt}")).await;
        if hide == "content" {
            assert_eq!(r["error"]["code"], "permissiondenied", "{r}");
            let r = alice.api_post(&format!("{restore}{t}")).await;
            assert_eq!(ok(&r)["undelete"]["ts-kept"], json!([held, kept]), "{r}");
        } else {
            assert_eq!(ok(&r)["undelete"]["ts-kept"], json!([held, kept]), "{r}");
        }
        assert_eq!(
            given(&mut bob, held).await,
            (false, true, true, true),
            "{title}: outside the suppression group"
        );
        assert_eq!(
            given(&mut alice, held).await,
            (true, true, true, true),
            "{title}: the suppression group"
        );
        assert_eq!(
            given(&mut bob, kept).await,
            (false, true, true, false),
            "{title}: kept back for the deletion group"
        );
    }
    drain(&database).await;
    rebuilds_alike(&database).await;
}

/// 09 §5.3 (0023 A31): whoever reads what was deleted, by the deletion group's membership
/// or by a group that includes it, may undelete an entity as they may a page, with the
/// right to; so may a job's revert that they ask for.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_undeletes_an_entity() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    // Alice owns the wiki, and is in neither its deletion group nor its suppression group.
    let (_database, app, mut alice) = instance("ownerundeletes").await;
    let token = alice.csrf().await;
    let t = enc(&token);
    save(&mut alice, &token, "Project:Gone", "Text.").await;
    let q = item(&mut alice, "Goner", &t).await;
    for title in ["Project:Gone".to_string(), format!("Item:{q}")] {
        let r = alice
            .api_post(&format!("action=delete&title={title}&token={t}"))
            .await;
        ok(&r);
        let r = alice
            .api_post(&format!("action=undelete&title={title}&token={t}"))
            .await;
        assert!(r.get("error").is_none(), "{title}: {r}");
    }
    let r = alice
        .api_post(&format!(
            "action=delete&title=Item:{q}&batch=sweep&token={t}"
        ))
        .await;
    let batch = ok(&r)["batch"].as_u64().unwrap_or_else(|| panic!("{r}"));
    let revert = ask_revert(&mut alice, &token, batch).await;
    run_job(&app).await;
    assert_eq!(reverted(&mut alice, revert).await, (1, Vec::new()));
    let e = alice.api(&format!("action=wbgetentities&ids={q}")).await;
    assert_eq!(e["entities"][&q]["labels"]["en"]["value"], "Goner", "{e}");
}

/// 09 §4.3 (0023 A32): an entity is undeleted in part as a page is, by `revisions` or by
/// `timestamps`: what is not named stays hidden for the deletion group, one that was
/// suppressed for the suppression group, and the answer lists it. The latest revision is not
/// kept back, since the entity says what it left. An undeletion that names no revision of
/// the entity leaves it deleted.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_entity_is_undeleted_in_part() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = moderated("entityinpart").await;
    let t = enc(&token);
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    grant(&app, "Bob", "sysop").await;
    // An item of four revisions, each with its label, and their IDs and times.
    let labels = ["Partfirst", "Partsecond", "Partthird", "Partfourth"];
    let made = async |c: &mut Client| -> (String, Vec<(u64, String)>) {
        let q = item(c, labels[0], &t).await;
        for label in &labels[1..] {
            // Each in a second of its own, for `timestamps`.
            tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
            let r = c
                .api_post(&format!(
                    "action=wbsetlabel&id={q}&language=en&value={label}&token={t}"
                ))
                .await;
            assert_eq!(r["success"], 1, "{r}");
        }
        let r = c
            .api(&format!(
                "action=query&prop=revisions&titles=Item:{q}&rvprop=ids%7Ctimestamp\
                 &rvlimit=10&rvdir=newer"
            ))
            .await;
        let rows = r["query"]["pages"][0]["revisions"]
            .as_array()
            .unwrap_or_else(|| panic!("{r}"))
            .iter()
            .map(|r| {
                (
                    r["revid"].as_u64().unwrap(),
                    r["timestamp"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        (q, rows)
    };
    // Whether a reader is given the change set of a revision, and what is said of it.
    let given = async |c: &mut Client, revid: u64, label: &str| {
        let r = c
            .api(&format!(
                "action=query&prop=revisions&revids={revid}&rvslots=main\
                 &rvprop=ids%7Cuser%7Ccomment%7Ccontent"
            ))
            .await;
        let row = &r["query"]["pages"][0]["revisions"][0];
        (
            r.to_string().contains(label),
            row["texthidden"] == true,
            row["suppressed"] == true,
        )
    };

    let (q, revs) = made(&mut alice).await;
    assert_eq!(revs.len(), 4, "{revs:?}");
    let ids: Vec<u64> = revs.iter().map(|r| r.0).collect();
    let r = alice
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={}&hide=content%7Ccomment%7Cuser\
             &suppress=yes&token={t}",
            ids[0]
        ))
        .await;
    assert_eq!(r["revisiondelete"]["items"][0]["status"], "Success", "{r}");
    let deleting = format!("action=delete&title=Item:{q}&token={t}");
    ok(&alice.api_post(&deleting).await);
    let undelete = format!("action=undelete&title=Item:{q}&token={t}");
    let shown = async |c: &mut Client, q: &str| {
        let e = c.api(&format!("action=wbgetentities&ids={q}")).await;
        e["entities"][q]["labels"]["en"]["value"]
            .as_str()
            .map(str::to_string)
    };
    for (names, why) in [
        ("&revisions=999999", "another's"),
        ("&revisions=", "none"),
        ("&timestamps=2001-01-01T00:00:00Z", "another time"),
        (
            &format!("&revisions={}%7C{}", ids[1], ids[2]),
            "all but the latest",
        ),
    ] {
        let r = alice.api_post(&format!("{undelete}{names}")).await;
        assert_eq!(r["error"]["code"], "cantundelete", "{why}: {r}");
        assert_eq!(shown(&mut anon, &q).await, None, "{why}");
    }
    let r = alice
        .api_post(&format!("{undelete}&revisions={}%7C{}", ids[1], ids[3]))
        .await;
    assert_eq!(ok(&r)["undelete"]["revisions"], 2, "{r}");
    assert_eq!(r["undelete"]["ts-kept"], json!([ids[0], ids[2]]), "{r}");
    assert_eq!(shown(&mut anon, &q).await.as_deref(), Some(labels[3]));
    let after = async |anon: &mut Client, bob: &mut Client, alice: &mut Client, when: &str| {
        for (i, (nobody, sysop, suppressor)) in [
            ((false, true, true), (false, true, true), (true, true, true)),
            (
                (true, false, false),
                (true, false, false),
                (true, false, false),
            ),
            (
                (false, true, false),
                (true, true, false),
                (true, true, false),
            ),
            (
                (true, false, false),
                (true, false, false),
                (true, false, false),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            for (who, c, expected) in [
                ("nobody", &mut *anon, nobody),
                ("the deletion group", &mut *bob, sysop),
                ("the suppression group", &mut *alice, suppressor),
            ] {
                assert_eq!(
                    given(c, ids[i], labels[i]).await,
                    expected,
                    "{when}: revision {i} for {who}"
                );
            }
        }
    };
    after(&mut anon, &mut bob, &mut alice, "undeleted in part").await;

    // By time, and whole.
    let (byt, revs) = made(&mut alice).await;
    let deleting = format!("action=delete&title=Item:{byt}&token={t}");
    ok(&alice.api_post(&deleting).await);
    let r = alice
        .api_post(&format!(
            "action=undelete&title=Item:{byt}&timestamps={}%7C{}&token={t}",
            enc(&revs[2].1),
            enc(&revs[3].1)
        ))
        .await;
    assert_eq!(
        ok(&r)["undelete"]["ts-kept"],
        json!([revs[0].0, revs[1].0]),
        "{r}"
    );
    assert_eq!(
        given(&mut anon, revs[0].0, labels[0]).await,
        (false, true, false)
    );
    assert_eq!(
        given(&mut anon, revs[2].0, labels[2]).await,
        (true, false, false)
    );
    // The event names what stays hidden, as a page's does (09 §4.3; 16 §2.3).
    let restored = async |c: &mut Client| {
        let l = c
            .api("action=query&list=logevents&letype=delete&leprop=type%7Cdetails&lelimit=1")
            .await;
        let event = l["query"]["logevents"][0].clone();
        assert_eq!(event["action"], "restore", "{l}");
        event["params"]["kept"].clone()
    };
    assert_eq!(
        restored(&mut alice).await,
        json!([revs[0].0, revs[1].0]),
        "kept back"
    );
    ok(&alice.api_post(&deleting).await);
    let r = alice
        .api_post(&format!("action=undelete&title=Item:{byt}&token={t}"))
        .await;
    assert_eq!(ok(&r)["undelete"]["revisions"], 4, "{r}");
    assert_eq!(r["undelete"]["ts-kept"], json!([]), "{r}");
    drain(&database).await;
    rebuilds_alike(&database).await;
    after(&mut anon, &mut bob, &mut alice, "after a rebuild").await;
}

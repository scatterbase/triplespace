//! What of a list of grants a database lacks, so that only that is given (0013 §4, A142):
//! [`missing`] reads the statements of [`crate::grants`] as what should hold, the catalogue
//! as what does, and answers with the statements between the two. A grant that is there is
//! not given again: giving it rewrites the catalogue's row of the table, which every
//! session then reads anew, and waits for whoever has the table to itself.
//!
//! The list stays the one in [`crate::grants`]. Its statements are carried out here on what
//! the catalogue says, in their order, by Postgres's own rules: a later one takes back what
//! an earlier one gave, and a privilege revoked on a table goes from its columns too.

use std::collections::{BTreeMap, BTreeSet};

use tokio_postgres::GenericClient;

/// What a privilege is on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum On {
    Schema(String),
    Table(String),
    Sequence(String),
    Function(String),
    /// What tables made later in the schema are given.
    NewTables(String),
    /// What sequences made later in the schema are given.
    NewSequences(String),
    /// Membership of a role.
    Role(String),
}

/// A privilege, and the column it is on, which is empty for the whole.
type Privilege = (String, String);

/// Who holds what: by object and role, its privileges.
type Held = BTreeMap<(On, String), BTreeSet<Privilege>>;

/// What [`Held`] calls a membership, which has no privilege's name.
const MEMBER: &str = "MEMBER";

/// The names of the tables and sequences there are, each `schema.name`.
#[derive(Debug, Default)]
struct Objects {
    tables: Vec<String>,
    sequences: Vec<String>,
}

impl Objects {
    fn of(names: &[String], schema: &str) -> Vec<String> {
        names
            .iter()
            .filter(|n| n.split('.').next() == Some(schema))
            .cloned()
            .collect()
    }
}

/// `list` at its commas, those inside parentheses left alone.
fn items(list: &str) -> Vec<String> {
    let mut depth = 0;
    list.split(|c: char| {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        c == ',' && depth == 0
    })
    .map(|s| s.trim().to_owned())
    .collect()
}

/// The functions a list of grants names, as it writes them.
fn functions(sql: &str) -> Vec<String> {
    statements(sql)
        .iter()
        .filter_map(|s| s.split_once(" ON FUNCTION "))
        .flat_map(|(_, rest)| {
            let end = rest.rfind(" TO ").or_else(|| rest.rfind(" FROM "));
            items(&rest[..end.unwrap_or(rest.len())])
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// The statements of `sql`, each on one line with single spaces.
fn statements(sql: &str) -> Vec<String> {
    sql.split(';')
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
        .collect()
}

/// Carries out one `GRANT`, `REVOKE` or `ALTER DEFAULT PRIVILEGES` on `held`, and answers
/// `None` for one written in a way this does not read.
fn carry_out(statement: &str, objects: &Objects, held: &mut Held) -> Option<()> {
    let (defaults, statement) = match statement.strip_prefix("ALTER DEFAULT PRIVILEGES IN SCHEMA ")
    {
        Some(rest) => {
            let at = rest.find(" GRANT ").or_else(|| rest.find(" REVOKE "))?;
            (Some(items(&rest[..at])), &rest[at + 1..])
        }
        None => (None, statement),
    };
    let (give, rest) = match statement.strip_prefix("GRANT ") {
        Some(rest) => (true, rest),
        None => (false, statement.strip_prefix("REVOKE ")?),
    };
    let (what, roles) = rest.rsplit_once(if give { " TO " } else { " FROM " })?;
    let (privileges, on) = match what.split_once(" ON ") {
        Some((privileges, on)) => {
            let on: Vec<On> = match (defaults, on) {
                (Some(schemas), "TABLES") => schemas.into_iter().map(On::NewTables).collect(),
                (Some(schemas), "SEQUENCES") => schemas.into_iter().map(On::NewSequences).collect(),
                (Some(_), _) => return None,
                (None, on) => {
                    if let Some(schemas) = on.strip_prefix("SCHEMA ") {
                        items(schemas).into_iter().map(On::Schema).collect()
                    } else if let Some(schemas) = on.strip_prefix("ALL TABLES IN SCHEMA ") {
                        let of = |s: &String| Objects::of(&objects.tables, s);
                        items(schemas).iter().flat_map(of).map(On::Table).collect()
                    } else if let Some(schemas) = on.strip_prefix("ALL SEQUENCES IN SCHEMA ") {
                        let of = |s: &String| Objects::of(&objects.sequences, s);
                        items(schemas)
                            .iter()
                            .flat_map(of)
                            .map(On::Sequence)
                            .collect()
                    } else if let Some(functions) = on.strip_prefix("FUNCTION ") {
                        items(functions).into_iter().map(On::Function).collect()
                    } else if on.split(", ").all(|t| !t.contains(' ')) {
                        items(on).into_iter().map(On::Table).collect()
                    } else {
                        return None;
                    }
                }
            };
            (privileges, on)
        }
        // A membership.
        None if defaults.is_none() && !what.contains([' ', '(']) => {
            (MEMBER, vec![On::Role(what.to_owned())])
        }
        None => return None,
    };
    let privileges: Vec<Privilege> = items(privileges)
        .iter()
        .flat_map(|p| match p.split_once(" (") {
            None => vec![(p.clone(), String::new())],
            Some((p, columns)) => items(columns.trim_end_matches(')'))
                .into_iter()
                .map(|c| (p.to_owned(), c))
                .collect(),
        })
        .collect();
    for on in on {
        for role in items(roles) {
            let of = held
                .entry((on.clone(), role.to_ascii_lowercase()))
                .or_default();
            for p in &privileges {
                if give {
                    of.insert(p.clone());
                } else {
                    revoke(of, p);
                }
            }
        }
    }
    Some(())
}

/// Takes `privilege` from what a role has of an object: from the whole, its columns too.
fn revoke(of: &mut BTreeSet<Privilege>, (privilege, column): &Privilege) {
    of.retain(|(p, c)| {
        (p != privilege && privilege != "ALL") || (!column.is_empty() && c != column)
    });
}

/// The statement that gives or takes `privileges`.
fn statement(give: bool, on: &On, role: &str, privileges: &BTreeSet<Privilege>) -> String {
    let (verb, to) = if give {
        ("GRANT", "TO")
    } else {
        ("REVOKE", "FROM")
    };
    let list = privileges
        .iter()
        .map(|(p, c)| {
            if c.is_empty() {
                p.clone()
            } else {
                format!("{p} ({c})")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    match on {
        On::Schema(s) => format!("{verb} {list} ON SCHEMA {s} {to} {role}"),
        On::Table(t) => format!("{verb} {list} ON TABLE {t} {to} {role}"),
        On::Sequence(s) => format!("{verb} {list} ON SEQUENCE {s} {to} {role}"),
        On::Function(f) => format!("{verb} {list} ON FUNCTION {f} {to} {role}"),
        On::NewTables(s) => {
            format!("ALTER DEFAULT PRIVILEGES IN SCHEMA {s} {verb} {list} ON TABLES {to} {role}")
        }
        On::NewSequences(s) => {
            format!("ALTER DEFAULT PRIVILEGES IN SCHEMA {s} {verb} {list} ON SEQUENCES {to} {role}")
        }
        On::Role(r) => format!("{verb} {r} {to} {role}"),
    }
}

/// The statements that make of `held` what `grants` makes of it, and none where it is that
/// already: what is there and should not be is taken first, and then what is not there given,
/// with what the taking took of a table's columns.
fn between(grants: &str, objects: &Objects, held: &Held) -> Vec<String> {
    let mut wanted = held.clone();
    for s in statements(grants) {
        // The lists are this crate's own, and a test reads every statement of them.
        assert!(
            carry_out(&s, objects, &mut wanted).is_some(),
            "a grant of `grants` that `acl` cannot read: {s}"
        );
    }
    let none = BTreeSet::new();
    let (mut take, mut give) = (Vec::new(), Vec::new());
    for ((on, role), want) in &wanted {
        let mut have = held
            .get(&(on.clone(), role.clone()))
            .unwrap_or(&none)
            .clone();
        let gone: BTreeSet<Privilege> = have.difference(want).cloned().collect();
        if !gone.is_empty() {
            for p in &gone {
                revoke(&mut have, p);
            }
            take.push(statement(false, on, role, &gone));
        }
        let new: BTreeSet<Privilege> = want.difference(&have).cloned().collect();
        if !new.is_empty() {
            give.push(statement(true, on, role, &new));
        }
    }
    take.append(&mut give);
    take
}

/// What the catalogue says each role of `roles`, and everyone, holds in the four schemas,
/// and of the functions named. Default privileges are the connection's role's own, which are
/// those that `ALTER DEFAULT PRIVILEGES` changes.
const HELD: &str = "
WITH role AS (
  SELECT oid, rolname::text AS name FROM pg_roles WHERE rolname = ANY($1)
  UNION ALL SELECT 0, 'public'
), space AS (
  SELECT oid, nspname::text AS name, nspacl FROM pg_namespace
   WHERE nspname IN ('log', 'view', 'ops', 'private')
)
SELECT 'schema', s.name, role.name, a.privilege_type, ''
  FROM space s, aclexplode(s.nspacl) a JOIN role ON role.oid = a.grantee
UNION ALL
SELECT CASE c.relkind WHEN 'S' THEN 'sequence' ELSE 'table' END,
       s.name || '.' || quote_ident(c.relname), role.name, a.privilege_type, ''
  FROM pg_class c JOIN space s ON s.oid = c.relnamespace,
       aclexplode(c.relacl) a JOIN role ON role.oid = a.grantee
 WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S')
UNION ALL
SELECT 'table', s.name || '.' || quote_ident(c.relname), role.name, a.privilege_type, t.attname::text
  FROM pg_attribute t JOIN pg_class c ON c.oid = t.attrelid
       JOIN space s ON s.oid = c.relnamespace,
       aclexplode(t.attacl) a JOIN role ON role.oid = a.grantee
UNION ALL
SELECT 'function', f.name, role.name, a.privilege_type, ''
  FROM unnest($2::text[]) AS f(name) JOIN pg_proc p ON p.oid = to_regprocedure(f.name),
       aclexplode(coalesce(p.proacl, acldefault('f', p.proowner))) a
       JOIN role ON role.oid = a.grantee
UNION ALL
SELECT CASE d.defaclobjtype WHEN 'S' THEN 'new sequences' ELSE 'new tables' END,
       s.name, role.name, a.privilege_type, ''
  FROM pg_default_acl d JOIN space s ON s.oid = d.defaclnamespace,
       aclexplode(d.defaclacl) a JOIN role ON role.oid = a.grantee
 WHERE d.defaclobjtype IN ('r', 'S')
   AND d.defaclrole = (SELECT oid FROM pg_roles WHERE rolname = current_user)
UNION ALL
SELECT 'role', r.name, m.name, 'MEMBER', ''
  FROM pg_auth_members g JOIN role r ON r.oid = g.roleid JOIN role m ON m.oid = g.member";

/// The tables and sequences of the four schemas, whoever holds something of them.
const OBJECTS: &str = "
SELECT c.relkind = 'S', n.nspname::text || '.' || quote_ident(c.relname)
  FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
 WHERE n.nspname IN ('log', 'view', 'ops', 'private')
   AND c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S')";

/// The statements that give what `grants` gives and the database lacks, and take what it
/// takes and the database has: none where there is nothing to do. It reads the catalogue, so
/// it waits for nothing and nobody waits for it.
///
/// # Errors
///
/// The database's.
pub async fn missing<C: GenericClient>(
    client: &C,
    roles: &[&str],
    grants: &str,
) -> Result<Vec<String>, tokio_postgres::Error> {
    let mut objects = Objects::default();
    for row in client.query(OBJECTS, &[]).await? {
        if row.get(0) {
            objects.sequences.push(row.get(1));
        } else {
            objects.tables.push(row.get(1));
        }
    }
    let mut held = Held::new();
    for row in client.query(HELD, &[&roles, &functions(grants)]).await? {
        let name: String = row.get(1);
        let on = match row.get::<_, &str>(0) {
            "schema" => On::Schema(name),
            "sequence" => On::Sequence(name),
            "function" => On::Function(name),
            "new tables" => On::NewTables(name),
            "new sequences" => On::NewSequences(name),
            "role" => On::Role(name),
            _ => On::Table(name),
        };
        held.entry((on, row.get(2)))
            .or_default()
            .insert((row.get(3), row.get(4)));
    }
    Ok(between(grants, &objects, &held))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn objects() -> Objects {
        Objects {
            tables: ["log.a", "log.b", "view.v"].map(str::to_owned).into(),
            sequences: vec!["log.s".into()],
        }
    }

    /// Runs `sql` on nothing, as [`between`] does.
    fn after(sql: &str) -> Held {
        let mut held = Held::new();
        for s in statements(sql) {
            carry_out(&s, &objects(), &mut held).unwrap_or_else(|| panic!("{s}"));
        }
        held
    }

    /// 0013 §4 (A142): what is missing is given and nothing else, and a privilege that is
    /// taken from a table leaves its columns' grants as they should be.
    #[test]
    fn only_what_is_missing_is_given() {
        let list = "GRANT SELECT, UPDATE ON ALL TABLES IN SCHEMA log TO r, q;
                    REVOKE UPDATE ON ALL TABLES IN SCHEMA log FROM r;
                    GRANT UPDATE (x, y), DELETE ON log.a TO r;
                    GRANT USAGE ON ALL SEQUENCES IN SCHEMA log TO r;
                    ALTER DEFAULT PRIVILEGES IN SCHEMA log, view GRANT SELECT ON TABLES TO r;
                    REVOKE ALL ON FUNCTION log.f(text, bigint) FROM PUBLIC;
                    GRANT EXECUTE ON FUNCTION log.f(text, bigint) TO r;
                    GRANT USAGE ON SCHEMA log TO r;
                    GRANT q TO r;";
        let nothing: Vec<String> = Vec::new();
        assert_eq!(between(list, &objects(), &after(list)), nothing);

        // What an earlier version gave and this one takes back.
        let mut held = after(list);
        let of = |held: &mut Held, on: On, role: &str, p: &str| {
            held.entry((on, role.into()))
                .or_default()
                .insert((p.into(), String::new()));
        };
        of(&mut held, On::Table("log.a".into()), "r", "UPDATE");
        of(
            &mut held,
            On::Function("log.f(text, bigint)".into()),
            "public",
            "EXECUTE",
        );
        assert_eq!(
            between(list, &objects(), &held),
            [
                "REVOKE UPDATE ON TABLE log.a FROM r",
                "REVOKE EXECUTE ON FUNCTION log.f(text, bigint) FROM public",
                "GRANT UPDATE (x), UPDATE (y) ON TABLE log.a TO r",
            ]
        );

        // Nothing held, as after a restore without privileges.
        assert_eq!(
            between(list, &objects(), &Held::new()),
            [
                "GRANT USAGE ON SCHEMA log TO r",
                "GRANT SELECT, UPDATE ON TABLE log.a TO q",
                "GRANT DELETE, SELECT, UPDATE (x), UPDATE (y) ON TABLE log.a TO r",
                "GRANT SELECT, UPDATE ON TABLE log.b TO q",
                "GRANT SELECT ON TABLE log.b TO r",
                "GRANT USAGE ON SEQUENCE log.s TO r",
                "GRANT EXECUTE ON FUNCTION log.f(text, bigint) TO r",
                "ALTER DEFAULT PRIVILEGES IN SCHEMA log GRANT SELECT ON TABLES TO r",
                "ALTER DEFAULT PRIVILEGES IN SCHEMA view GRANT SELECT ON TABLES TO r",
                "GRANT q TO r",
            ]
        );
    }

    /// Every statement of the lists is one this reads, and what it does not read it says.
    #[test]
    fn every_grant_is_read() {
        use crate::grants::{GRANTS, partition_grants};
        let lists = format!(
            "{GRANTS}{}{}",
            partition_grants(7, false),
            partition_grants(8, true)
        );
        after(&lists);
        assert!(functions(&lists).contains(&"ops.caller_key(text, text)".to_owned()));
        for other in [
            "GRANT SELECT ON ALL ROUTINES IN SCHEMA log TO r",
            "ALTER DEFAULT PRIVILEGES IN SCHEMA log GRANT EXECUTE ON FUNCTIONS TO r",
            "ALTER TABLE log.record ENABLE ROW LEVEL SECURITY",
        ] {
            let read = carry_out(other, &objects(), &mut Held::new());
            assert_eq!(read, None, "{other}");
        }
    }
}

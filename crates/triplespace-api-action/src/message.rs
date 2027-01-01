//! What an error or a warning says, and the form it is said in (0012 §4, A108; 18 §2.6): a
//! message key with its parameters, answered as `errorformat` asks.
//!
//! The text of every format is made from the key, so there is one source for it: the build's
//! messages (`i18n/en.json`), or with `errorsuselocal` the wiki's Interface pages over them. A
//! message MediaWiki or Wikibase also has keeps the key it has there, and one that is only
//! Triplespace's is `ts-apierror-…` or `ts-apiwarn-…`. An error with no key of its own yet
//! says its English text through `rawmessage`, which is what MediaWiki does.

use std::borrow::Cow;

use serde_json::{Map, Value, json};

use crate::interface::Texts;
use crate::params::Params;
use crate::response::ApiError;

/// The key of a text that is no message: its one parameter is the text.
pub const RAW: &str = "rawmessage";

/// A message's parameter, in the forms `errorformat=raw` tells apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Param {
    /// A text, never read as wikitext.
    Text(String),
    /// A number.
    Number(usize),
    /// Texts listed with commas.
    List(Vec<String>),
    /// Names of parameters, quoted and listed as in a sentence: `"titles" and "pageids"`.
    Names(Vec<String>),
}

impl Param {
    /// Its text, where `and` is what stands before a list's last name.
    fn text(&self, and: &str) -> String {
        match self {
            Self::Text(t) => t.clone(),
            Self::Number(n) => n.to_string(),
            Self::List(l) => l.join(", "),
            Self::Names(l) => {
                let quoted: Vec<String> = l.iter().map(|n| format!("\"{n}\"")).collect();
                match quoted.split_last() {
                    Some((last, most)) if !most.is_empty() => {
                        format!("{}{and} {last}", most.join(", "))
                    }
                    _ => quoted.concat(),
                }
            }
        }
    }

    fn raw(&self) -> Value {
        match self {
            Self::Text(t) => json!({"plaintext": t}),
            Self::Number(n) => json!({"num": n}),
            Self::List(l) => Self::listed(l, "comma"),
            Self::Names(l) => Self::listed(l, "text"),
        }
    }

    fn listed(of: &[String], how: &str) -> Value {
        json!({
            "list": of.iter().map(|t| json!({"plaintext": t})).collect::<Vec<_>>(),
            "type": how,
        })
    }
}

/// A message: its key and its parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// The key, `paramvalidator-missingparam`.
    pub key: Cow<'static, str>,
    /// `$1`, `$2`, …
    pub params: Vec<Param>,
}

impl Message {
    /// A text that is no message.
    #[must_use]
    pub fn raw(text: &str) -> Self {
        Self {
            key: RAW.into(),
            params: vec![Param::Text(text.to_owned())],
        }
    }

    /// The message in English, as the build ships it.
    #[must_use]
    pub fn english(&self) -> String {
        self.said(None)
    }

    /// The message in the texts given, or as the build ships it.
    fn said(&self, texts: Option<&Texts>) -> String {
        let of = |key: &str| {
            texts
                .and_then(|t| t.of_the_wiki(key))
                .or_else(|| crate::interface::shipped_text(key))
        };
        let Some(text) = of(&self.key) else {
            return format!("⧼{}⧽", self.key);
        };
        let and = of("and").unwrap_or(",");
        let args: Vec<String> = self.params.iter().map(|p| p.text(and)).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        crate::interface::with_args(text, &args)
    }
}

/// `errorformat`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ErrorFormat {
    /// The one `error` object, and warnings by module, in English.
    #[default]
    Bc,
    /// Lists, with the message as plain text.
    Plaintext,
    /// Lists, with the message's wikitext.
    Wikitext,
    /// Lists, with the message as HTML.
    Html,
    /// Lists, with the message's key and parameters.
    Raw,
    /// Lists of codes.
    None,
}

impl ErrorFormat {
    /// The values `errorformat` takes, as `action=paraminfo` lists them.
    pub const NAMES: [&'static str; 6] = ["bc", "html", "none", "plaintext", "raw", "wikitext"];

    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "bc" => Self::Bc,
            "html" => Self::Html,
            "none" => Self::None,
            "plaintext" => Self::Plaintext,
            "raw" => Self::Raw,
            "wikitext" => Self::Wikitext,
            _ => return None,
        })
    }
}

/// How an answer says its errors and warnings.
#[derive(Debug, Default)]
pub struct Form {
    /// `errorformat`.
    pub format: ErrorFormat,
    /// Whether the answer is in `formatversion=2`.
    pub v2: bool,
    /// The wiki's own texts, where `errorsuselocal` asks for them and the caller may have
    /// them; the build's otherwise.
    pub texts: Option<Texts>,
    /// The path of the module that ran, `query+info`; `main` before one did.
    pub module: String,
}

impl Form {
    /// The form a request asks for, and the refusal of what it asks that there is none of:
    /// read before anything that can fail, so that every later refusal is in it.
    #[must_use]
    pub fn of(params: &Params) -> (Self, Option<ApiError>) {
        let version = params.formatversion();
        let asked = params.get("errorformat").unwrap_or("bc");
        let format = ErrorFormat::parse(asked);
        let form = Self {
            format: format.unwrap_or_default(),
            v2: version.as_ref().is_ok_and(|v| *v == 2),
            texts: None,
            module: "main".into(),
        };
        let refusal = match format {
            None => Some(ApiError::bad_value("errorformat", asked)),
            Some(_) => version.err(),
        };
        (form, refusal)
    }

    /// Whether errors and warnings are lists, and not `bc`'s.
    #[must_use]
    pub fn lists(&self) -> bool {
        self.format != ErrorFormat::Bc
    }

    /// One entry of `errors` or `warnings`.
    #[must_use]
    pub fn entry(&self, e: &ApiError, module: &str) -> Value {
        let message = e.message();
        let mut m = Map::new();
        m.insert("code".into(), json!(e.code));
        let star = |name: &str| if self.v2 { name } else { "*" }.to_owned();
        match self.format {
            ErrorFormat::Bc | ErrorFormat::None => {}
            ErrorFormat::Plaintext | ErrorFormat::Wikitext => {
                m.insert(star("text"), json!(message.said(self.texts.as_ref())));
            }
            // The messages the build ships hold no markup, so escaped is parsed. An
            // Interface page's markup is not parsed yet, and is escaped too.
            ErrorFormat::Html => {
                let text = message.said(self.texts.as_ref());
                m.insert(star("html"), json!(crate::html_escape(&text)));
            }
            ErrorFormat::Raw => {
                m.insert("key".into(), json!(message.key));
                let params: Vec<Value> = message.params.iter().map(Param::raw).collect();
                m.insert("params".into(), json!(params));
            }
        }
        if !e.extra.is_empty() {
            m.insert("data".into(), Value::Object(e.extra.clone()));
        }
        m.insert("module".into(), json!(module));
        Value::Object(m)
    }

    /// The module an error is about. Wikibase's modules say `main` for what Wikibase itself
    /// finds wrong, and their own path for what MediaWiki checks for every module.
    #[must_use]
    pub fn module_of(&self, e: &ApiError) -> &str {
        let key = e.message().key;
        let shared = key.starts_with("paramvalidator-") || key.starts_with("apierror-");
        if self.module.starts_with("wb") && !shared {
            "main"
        } else {
            &self.module
        }
    }
}

/// The path of the module a warning names: an action's own name, and `query+info` for a
/// module of `action=query`.
#[must_use]
pub fn path_of(module: &str) -> String {
    if crate::api::ACTION_MODULES.iter().any(|(n, _)| *n == module) {
        module.to_owned()
    } else {
        format!("query+{module}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(query: &str) -> Form {
        Form::of(&Params::parse(Some(query), None, false)).0
    }

    /// The string literals of the crate's source that are message keys of errors or warnings.
    fn keys_in(dir: &std::path::Path, found: &mut std::collections::BTreeSet<String>) {
        const PREFIXES: [&str; 8] = [
            "apierror-",
            "apiwarn-",
            "paramvalidator-",
            "ts-apierror-",
            "ts-apiwarn-",
            "wikibase-api-",
            "wikibase-parse-",
            "wikibase-validator-",
        ];
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                keys_in(&path, found);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let source = std::fs::read_to_string(&path).unwrap();
                // A key of MediaWiki's that has no prefix is known by where it stands.
                found.extend(source.split("ApiError::says(").skip(1).filter_map(|call| {
                    let (_, rest) = call.split_once(',')?;
                    let key = rest.trim_start().strip_prefix('"')?;
                    Some(key.split_once('"')?.0.to_owned())
                }));
                found.extend(
                    source
                        .split('"')
                        .filter(|s| {
                            PREFIXES
                                .iter()
                                .any(|p| s.starts_with(p) && s.len() > p.len())
                                && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
                        })
                        .map(str::to_owned),
                );
            }
        }
    }

    // 18 §2.6: an error is a message, whose text is in the binary's bundle.
    #[test]
    fn every_key_the_code_names_has_its_text_and_its_documentation() {
        let mut keys = std::collections::BTreeSet::new();
        let src = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
        keys_in(std::path::Path::new(src), &mut keys);
        assert!(keys.contains("paramvalidator-missingparam"), "{keys:?}");
        assert!(keys.contains("selfmove"), "{keys:?}");
        keys.extend([RAW.into(), "and".into()]);
        keys.insert("wikibase-conflict-patched".into());
        let documented: Map<String, Value> =
            serde_json::from_str(include_str!("../../../i18n/qqq.json")).unwrap();
        for key in keys {
            assert!(
                crate::interface::shipped_text(&key).is_some(),
                "{key} is not in i18n/en.json"
            );
            assert!(
                documented.contains_key(&key),
                "{key} is not in i18n/qqq.json"
            );
        }
    }

    #[test]
    fn names_are_listed_as_in_a_sentence() {
        let e = ApiError::one_of(&["titles", "pageids", "revids"]);
        assert_eq!(e.code, "missingparam");
        assert_eq!(
            e.info,
            "One of the parameters \"titles\", \"pageids\" and \"revids\" is required."
        );
        let two = ApiError::not_together(&["a", "b"]);
        assert_eq!(
            two.info,
            "The parameters \"a\" and \"b\" can not be used together."
        );
        assert_eq!(
            form("errorformat=raw").entry(&two, "main")["params"],
            json!([{"list": [{"plaintext": "a"}, {"plaintext": "b"}], "type": "text"}, {"num": 2}])
        );
        assert_eq!(
            ApiError::one_of(&["a"]).info,
            "One of the parameters \"a\" is required."
        );
    }

    #[test]
    fn a_parameter_is_never_read_as_a_message() {
        let e = ApiError::bad_value("$2", "$1 <b>");
        assert_eq!(e.info, "Unrecognized value for parameter \"$2\": $1 <b>.");
        let html = form("errorformat=html&formatversion=2").entry(&e, "main");
        assert_eq!(
            html["html"],
            "Unrecognized value for parameter &quot;$2&quot;: $1 &lt;b&gt;."
        );
    }

    // 18 §2.6, from Wikidata's answers.
    #[test]
    fn an_entry_says_what_its_format_says() {
        let e = ApiError::unrecognized_value("inprop", "bogus");
        let entry = |q: &str| form(q).entry(&e, "query+info");
        let data = json!({"values": ["bogus"]});
        let text = "Unrecognized value for parameter \"inprop\": bogus.";
        assert_eq!(
            entry("errorformat=plaintext&formatversion=2"),
            json!({"code": "unrecognizedvalues", "text": text, "data": data, "module": "query+info"})
        );
        assert_eq!(
            entry("errorformat=wikitext"),
            json!({"code": "unrecognizedvalues", "*": text, "data": data, "module": "query+info"})
        );
        assert_eq!(
            entry("errorformat=none&formatversion=2"),
            json!({"code": "unrecognizedvalues", "data": data, "module": "query+info"})
        );
        assert_eq!(
            entry("errorformat=raw"),
            json!({
                "code": "unrecognizedvalues",
                "key": "paramvalidator-unrecognizedvalues",
                "params": [
                    {"plaintext": "inprop"},
                    {"plaintext": "bogus"},
                    {"list": [{"plaintext": "bogus"}], "type": "comma"},
                    {"num": 1},
                ],
                "data": data,
                "module": "query+info",
            })
        );
        let unkeyed = ApiError::new("ts-something", "Something is wrong.");
        assert_eq!(
            form("errorformat=raw").entry(&unkeyed, "edit"),
            json!({
                "code": "ts-something",
                "key": "rawmessage",
                "params": [{"plaintext": "Something is wrong."}],
                "module": "edit",
            })
        );
    }

    #[test]
    fn the_module_is_the_one_wikibase_and_mediawiki_name() {
        let mut f = form("errorformat=raw");
        let shared = ApiError::missing_param("search");
        let own = ApiError::says("no-such-entity", "wikibase-api-no-such-entity", &[&"Q1"]);
        assert_eq!(f.module_of(&shared), "main");
        f.module = "wbsearchentities".into();
        assert_eq!(f.module_of(&shared), "wbsearchentities");
        assert_eq!(f.module_of(&own), "main");
        assert_eq!(path_of("info"), "query+info");
        assert_eq!(path_of("query"), "query");
        assert_eq!(path_of("wbparsevalue"), "wbparsevalue");
    }

    #[test]
    fn an_unknown_format_or_version_is_refused_in_a_form_there_is() {
        let of = |q: &str| Form::of(&Params::parse(Some(q), None, false));
        let (f, refused) = of("errorformat=bogus&formatversion=2");
        assert_eq!(f.format, ErrorFormat::Bc);
        assert!(f.v2);
        assert_eq!(refused.unwrap().code, "badvalue");
        let (f, refused) = of("errorformat=raw&formatversion=9");
        assert_eq!(f.format, ErrorFormat::Raw);
        assert_eq!(refused.unwrap().code, "badvalue");
        for name in ErrorFormat::NAMES {
            assert!(of(&format!("errorformat={name}")).1.is_none());
        }
    }
}

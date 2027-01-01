//! `action=options` (0027 §6; compat §2.3): MediaWiki's module over the registered
//! preference keys. `reset` restores every default; `change` takes `name=value` pairs,
//! and `optionname` with `optionvalue` one pair whose value may hold `|`; a name without
//! a value resets that key. A key the registry does not know, or a value that does not
//! fit its type, is refused with MediaWiki's validation warning and not stored, and the
//! rest of the request still applies, as MediaWiki does. The caller needs
//! `editmyoptions`, a POST and the CSRF token.

use serde_json::{Value, json};
use triplespace_accounts::preferences::{self, PreferenceRegistry};

use crate::api::Ctx;
use crate::prefs::from_mediawiki;
use crate::response::{ApiError, ApiResponse};

/// `action=options`.
pub async fn run(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    let Some(actor) = ctx.caller.identity.actor_key.clone() else {
        return Err(ApiError::says("notloggedin", "prefsnologintext2", &[]));
    };
    ctx.caller.require("editmyoptions")?;
    ctx.caller.check_csrf(&ctx.app, &ctx.params)?;
    let registry = PreferenceRegistry::embedded();
    let mut response = ApiResponse::default();
    let reset = ctx.params.flag("reset");
    // Each with the parameter that gives its value.
    let mut pairs: Vec<(&str, String, Option<String>)> = ctx
        .params
        .list("change")
        .into_iter()
        .map(|c| match c.split_once('=') {
            Some((k, v)) => ("change", k.to_string(), Some(v.to_string())),
            None => ("change", c, None),
        })
        .collect();
    if let Some(name) = ctx.params.get("optionname") {
        pairs.push((
            "optionvalue",
            name.to_string(),
            ctx.params.get("optionvalue").map(str::to_owned),
        ));
    }
    if !reset && pairs.is_empty() {
        return Err(ApiError::says("nochanges", "apierror-nochanges", &[]));
    }
    let mut writes: Vec<(String, Option<Value>)> = Vec::new();
    for (param, key, value) in pairs {
        let Some(def) = registry.lookup(&key) else {
            response.warn(
                "options",
                ApiError::warning(
                    "apiwarn-validationfailed",
                    &[&key, &"not a valid preference."],
                ),
            );
            continue;
        };
        match value {
            None => writes.push((key, None)),
            Some(text) => {
                let v = from_mediawiki(def, &text, |t| ctx.params.json(param, t));
                match def.check(&v) {
                    Ok(()) => writes.push((key, Some(v))),
                    Err(e) => {
                        response.warn(
                            "options",
                            ApiError::warning(
                                "apiwarn-validationfailed",
                                &[&key, &format!("{e}.")],
                            ),
                        );
                    }
                }
            }
        }
    }
    // An action of the accounts service, which runs on that pool's connection
    // (`api::connection_for`): its writes are one transaction on it, not on a second
    // connection from the same pool.
    if !ctx.client.begin_beside().await? {
        return Err(ApiError::internal(
            "a unit of work is already open on the connection",
        ));
    }
    let client: &tokio_postgres::Client = &ctx.client;
    let written = async {
        if reset {
            preferences::reset_all(client, &actor).await?;
        }
        for (key, value) in &writes {
            match value {
                Some(v) => preferences::set(client, &actor, key, v).await?,
                None => {
                    preferences::reset(client, &actor, key).await?;
                }
            }
        }
        Ok::<(), ApiError>(())
    }
    .await;
    let ended = ctx.client.finish(written.is_ok()).await;
    written?;
    ended?;
    response.body.insert("options".into(), json!("success"));
    Ok(response)
}

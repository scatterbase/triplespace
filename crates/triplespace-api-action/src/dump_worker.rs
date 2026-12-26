//! The dump worker (09 §9.7; 0118 A28): what tells the proxy that a dump was withdrawn.
//!
//! A dump is withdrawn by what the log holds that its snapshot did not see, which is
//! worked out from the dump's manifest when the dump is asked for. A proxy that keeps a
//! dump's file under its long life is not asked again, so the server looks without being
//! asked: every [`EVERY`] it reads which dumps of each tenant are withdrawn and queues
//! the tag of each it has not queued before (`dump:{tenant}:{name}`,
//! `triplespace_projections::purges::withdraw_dumps`), which the purge hook sends on.

use std::time::Duration;

use crate::App;

/// How often the dumps are looked at.
pub const EVERY: Duration = Duration::from_secs(30);

/// One pass: for each tenant with a directory under `dumps.dir`, the dumps found
/// withdrawn whose tag had not been queued, now queued. Returns them by tenant. Nothing
/// is done where the instance serves no dumps.
///
/// # Errors
///
/// The database's failure, as text.
pub async fn pass(app: &App) -> Result<Vec<(String, Vec<String>)>, String> {
    let Some(root) = app.dumps_dir() else {
        return Ok(Vec::new());
    };
    let Ok(entries) = std::fs::read_dir(root) else {
        return Ok(Vec::new());
    };
    let mut tenants: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    tenants.sort();
    let client = app.pool().get().await.map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for tenant in tenants {
        let withdrawn =
            triplespace_rdf::Withdrawn::read(&**client, &tenant, &root.join(&tenant)).await?;
        let names: Vec<String> = withdrawn.names().map(str::to_owned).collect();
        let queued =
            triplespace_projections::purges::withdraw_dumps(&**client, &tenant, &names).await?;
        if !queued.is_empty() {
            out.push((tenant, queued));
        }
    }
    Ok(out)
}

/// Runs passes for as long as the server does. A failure is reported once, and once more
/// when it clears.
pub async fn run_forever(app: App) {
    if app.dumps_dir().is_none() {
        return;
    }
    let mut failing = false;
    loop {
        match pass(&app).await {
            Ok(_) if failing => {
                eprintln!("dump worker: working again");
                failing = false;
            }
            Ok(_) => {}
            Err(e) => {
                if !failing {
                    eprintln!("dump worker: {e}");
                    failing = true;
                }
            }
        }
        tokio::time::sleep(EVERY).await;
    }
}

//! Plugins on the command line: `--plugins`, `--install-plugin`, `--update-plugin`,
//! `--remove-plugin` (see `help plugins` and `docs/PLUGINS.md`).

use super::{CliError, CliResult, Exit, arg};
use crate::context::AppContext;
use crate::plugins::index::SignedIndex;
use crate::plugins::{Offer, Plugins, Removal, permission_lines};
use crate::sync_engine::human_bytes;

/// The index, fetched now; the kept copy (with a note) when that fails.
fn index(plugins: &Plugins) -> CliResult<SignedIndex> {
    match plugins.fetch_index() {
        Ok(index) => Ok(index),
        Err(err) => match plugins.cached_index() {
            Some(cached) => {
                eprintln!("note: {err} Using the plugin list from the last check.");
                Ok(cached)
            }
            None => Err(CliError::Runtime(err.into())),
        },
    }
}

pub(super) fn run_list(ctx: &AppContext) -> CliResult<Exit> {
    let plugins = ctx.plugins();
    let index = index(plugins)?;
    let mut ids: Vec<String> =
        index.index.plugins.iter().map(|p| p.id.clone()).collect();
    for id in plugins.installed_ids() {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    if ids.is_empty() {
        outln!("No plugins are available yet.");
    }
    for id in ids {
        let installed = plugins.verify_installed(&id);
        let state = match (&installed, plugins.offer(&index.index, &id)) {
            (Err(err), _) if plugins.installed_ids().contains(&id) => err.to_string(),
            (_, Offer::Install(release)) => format!(
                "not installed ({} {}, {})",
                release.manifest.name,
                release.manifest.version,
                human_bytes(release.files.iter().map(|f| f.size).sum())
            ),
            (Ok(plugin), Offer::Update { to, asks_more }) => {
                let mut line = format!(
                    "installed {}, update to {} available",
                    plugin.manifest().version,
                    to.manifest.version
                );
                if !asks_more.is_empty() {
                    line.push_str(&format!(
                        " (also asks to: {})",
                        asks_more.join("; ")
                    ));
                }
                line
            }
            (Ok(plugin), _) => format!("installed {}", plugin.manifest().version),
            (Err(_), Offer::NeedsNewerApp) => "needs a newer SaveVault".to_string(),
            (Err(_), Offer::NotForThisSystem) => {
                format!("not available for {}", plugins.system())
            }
            (Err(_), Offer::UpToDate | Offer::Update { .. }) => {
                "not installed".to_string()
            }
        };
        outln!("{id:<14} {state}");
        if let Some(release) = index
            .index
            .plugin(&id)
            .and_then(|p| p.newest_for(savevault_plugin_api::SUPPORTED_APIS))
        {
            for line in permission_lines(&release.manifest) {
                outln!("{:<14} - {line}", "");
            }
        }
    }
    Ok(Exit::Success)
}

pub(super) fn run_install(ctx: &AppContext, args: &[String]) -> CliResult<Exit> {
    let id = arg(args, 1, "plugin")?;
    let index = index(ctx.plugins())?;
    known(&index, id)?;
    install(ctx, &index, id)
}

pub(super) fn run_update(ctx: &AppContext, args: &[String]) -> CliResult<Exit> {
    let id = arg(args, 1, "plugin")?;
    let index = index(ctx.plugins())?;
    known(&index, id)?;
    match ctx.plugins().offer(&index.index, id) {
        Offer::Update { .. } => install(ctx, &index, id),
        Offer::Install(_) => Err(CliError::Usage(format!(
            "{id} is not installed; install it with --install-plugin {id}"
        ))),
        Offer::UpToDate => {
            outln!("{id} is up to date.");
            Ok(Exit::Success)
        }
        Offer::NeedsNewerApp => Err(CliError::Runtime(anyhow::anyhow!(
            "{id} needs a newer SaveVault"
        ))),
        Offer::NotForThisSystem => Err(CliError::Runtime(anyhow::anyhow!(
            "{id} is not available for {}",
            ctx.plugins().system()
        ))),
    }
}

fn install(ctx: &AppContext, index: &SignedIndex, id: &str) -> CliResult<Exit> {
    let plugin = ctx
        .plugins()
        .install(index, id)
        .map_err(|err| CliError::Runtime(err.into()))?;
    outln!(
        "Installed {} {} at {}. Its files match the signed plugin list.",
        plugin.manifest().name,
        plugin.manifest().version,
        plugin.dir.display()
    );
    for line in permission_lines(plugin.manifest()) {
        outln!("  - {line}");
    }
    Ok(Exit::Success)
}

pub(super) fn run_remove(ctx: &AppContext, args: &[String]) -> CliResult<Exit> {
    let id = arg(args, 1, "plugin")?;
    match ctx
        .plugins()
        .remove(id)
        .map_err(|err| CliError::Usage(err.to_string()))?
    {
        Removal::Removed => outln!("Removed {id} and what it kept."),
        Removal::NothingToRemove => outln!("{id} is not installed; nothing to remove."),
    }
    Ok(Exit::Success)
}

fn known(index: &SignedIndex, id: &str) -> CliResult<()> {
    if index.index.plugin(id).is_some() {
        return Ok(());
    }
    let ids: Vec<&str> = index.index.plugins.iter().map(|p| p.id.as_str()).collect();
    Err(CliError::Usage(if ids.is_empty() {
        format!("Unknown plugin '{id}'. No plugins are available yet.")
    } else {
        format!("Unknown plugin '{id}'. Known: {}.", ids.join(", "))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::index::testing::TestSigner;

    #[test]
    fn an_unknown_plugin_is_a_usage_error_that_names_the_known_ones() {
        let signer = TestSigner::new();
        let bytes =
            br#"{"sequence":1,"plugins":[{"id":"mouse-look","releases":[]}]}"#.to_vec();
        let index =
            SignedIndex::verify(bytes.clone(), signer.sign(&bytes), &signer.key())
                .unwrap();

        match known(&index, "save-wizard") {
            Err(CliError::Usage(message)) => {
                assert!(message.contains("mouse-look"), "{message}")
            }
            other => panic!("expected a usage error, got {other:?}"),
        }
        assert!(known(&index, "mouse-look").is_ok());
    }
}

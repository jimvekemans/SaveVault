//! Steam accounts of multi-account games: `--label-steam-account`, `--steam-accounts`.

use super::{CliError, CliResult, Exit, arg, find_game_id, load};
use crate::context::AppContext;
use crate::models::{AccountSync, AppConfig, SteamAccountRoot};
use crate::steam_accounts::{
    DiscoveredSteamAccount, SteamAccountId, display_name_of, gather_steam_accounts,
};
use anyhow::{Context, Result, bail};
use std::collections::BTreeSet;

pub(super) fn run_label_steam_account(
    ctx: &AppContext,
    args: &[String],
) -> CliResult<Exit> {
    let raw_id = arg(args, 1, "Steam account ID or SteamID64")?;
    let label = arg(args, 2, "label (pass \"\" to clear)")?;
    let Some(account) = SteamAccountId::parse(raw_id) else {
        return Err(CliError::Usage(format!(
            "'{raw_id}' is not a valid Steam3 Account ID or 17-digit SteamID64."
        )));
    };
    let (config_path, mut config) = load(ctx)?;
    config.set_steam_account_label(&account, label);
    ctx.config_store().save(&config_path, &config)?;
    match label.trim() {
        "" => println!("Cleared the label of Steam account {account}."),
        label => println!("Labeled Steam account {account} as '{label}'."),
    }
    Ok(Exit::Success)
}

/// `--steam-accounts <GAME> <ID_OR_LABEL,...|all>`: back up only the chosen accounts' saves.
pub(super) fn run_steam_accounts(ctx: &AppContext, args: &[String]) -> CliResult<Exit> {
    let needle = arg(args, 1, "game")?;
    let selection = arg(
        args,
        2,
        "comma-separated Steam account IDs/labels, or 'all'",
    )?;
    let (config_path, mut config) = load(ctx)?;
    let game_id = find_game_id(&config, needle)?;
    let game = config
        .games
        .iter()
        .find(|g| g.id == game_id)
        .context("game vanished")?;
    let choice = AccountChoice {
        game_name: game.name.clone(),
        roots: game.steam_account_roots(),
        discovered: gather_steam_accounts(&config.provider_libraries),
    };
    if choice.roots.is_empty() {
        return Err(anyhow::anyhow!(
            "{} does not have per-account Steam save folders detected yet.",
            choice.game_name
        )
        .into());
    }
    let chosen = choice.gather_chosen_accounts(&config, selection)?;
    let game = config
        .games
        .iter_mut()
        .find(|g| g.id == game_id)
        .context("game vanished")?;
    for root in &choice.roots {
        game.set_steam_account_sync(&root.account, sync_of(&root.account, &chosen));
    }
    ctx.config_store().save(&config_path, &config)?;
    println!(
        "{} Steam accounts: {}",
        choice.game_name,
        choice.describe(&config, &chosen)
    );
    Ok(Exit::Success)
}

fn sync_of(account: &SteamAccountId, chosen: &BTreeSet<SteamAccountId>) -> AccountSync {
    if chosen.contains(account) {
        AccountSync::On
    } else {
        AccountSync::Off
    }
}

/// One game's account folders and the names known for them, for reading a user's choice.
struct AccountChoice {
    game_name: String,
    roots: Vec<SteamAccountRoot>,
    discovered: Vec<DiscoveredSteamAccount>,
}

impl AccountChoice {
    /// `all`, or a comma-separated list of account ids, labels or Steam names.
    fn gather_chosen_accounts(
        &self,
        config: &AppConfig,
        selection: &str,
    ) -> Result<BTreeSet<SteamAccountId>> {
        if selection.trim().eq_ignore_ascii_case("all") {
            return Ok(self.roots.iter().map(|r| r.account.clone()).collect());
        }
        selection
            .split(',')
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(|token| self.find_account(config, token))
            .collect()
    }

    /// The game's account that `token` names: its id, its label, or its Steam name.
    fn find_account(&self, config: &AppConfig, token: &str) -> Result<SteamAccountId> {
        if let Some(account) = SteamAccountId::parse(token)
            .filter(|a| self.roots.iter().any(|r| &r.account == a))
        {
            return Ok(account);
        }
        let wanted = token.to_lowercase();
        let named = |account: &SteamAccountId| {
            let label = config.steam_account_label(account).map(str::to_lowercase);
            let persona =
                display_name_of(&self.discovered, account).map(str::to_lowercase);
            label.as_deref() == Some(wanted.as_str())
                || persona.as_deref() == Some(wanted.as_str())
        };
        let matches: BTreeSet<&SteamAccountId> = self
            .roots
            .iter()
            .map(|r| &r.account)
            .filter(|a| named(a))
            .collect();
        match matches.into_iter().collect::<Vec<_>>().as_slice() {
            [one] => Ok((*one).clone()),
            [] => bail!(
                "No Steam account on {} matches '{token}'. Available: {}",
                self.game_name,
                self.roots
                    .iter()
                    .map(|r| self.display(config, &r.account))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            _ => bail!(
                "'{token}' matches several Steam accounts on {}. Use the numeric account ID.",
                self.game_name
            ),
        }
    }

    /// "Label (111)", else "Steam name (111)", else "Steam 111".
    fn display(&self, config: &AppConfig, account: &SteamAccountId) -> String {
        config.format_steam_account(account, display_name_of(&self.discovered, account))
    }

    /// "Alice (111) [on], Steam 222 [off]".
    fn describe(
        &self,
        config: &AppConfig,
        chosen: &BTreeSet<SteamAccountId>,
    ) -> String {
        self.roots
            .iter()
            .map(|root| {
                let name = self.display(config, &root.account);
                let state = if chosen.contains(&root.account) {
                    "on"
                } else {
                    "off"
                };
                format!("{name} [{state}]")
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}
